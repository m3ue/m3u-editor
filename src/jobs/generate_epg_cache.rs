use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use laravel::db::{Values, col};
use laravel::model::update;
use laravel::queue::{Queueable, job};
use laravel::task;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use crate::epg::cache::{self, BuildOptions};
use crate::jobs::PopulateDvrProgrammes;
use crate::models::Epg;
use crate::notifications::Notification;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, numbers, storage, strings};

/// How long a build holds its EPG (`GenerateEpgCache::$uniqueFor`, the build's `unique_for`):
/// longer than a rebuild may take, so a crashed worker can't hold it forever.
const BUILD_UNIQUE_MINUTES: i64 = 125;

/// The XMLTV parse of `EpgCacheService::cacheEpgData()`, queued by `StartEpgCache`, then the
/// rest of the build (the editor's `EpgCacheGenerated`): the metadata, the DVR programmes
/// (`PopulateDvrProgrammes`, which completes the cache) or the completion itself.
#[derive(Queueable)]
pub struct GenerateEpgCache {
    pub epg_id: i64,
    pub uuid: String,
    /// The XMLTV file to read.
    pub file: PathBuf,
    /// `epg-cache/{uuid}` on the editor's local disk; the cache goes in its `v2` directory.
    pub cache_root: PathBuf,
    /// The editor's `date_default_timezone_get()`, for the per-day buckets and timestamps.
    pub timezone: String,
    pub progress_ceiling: i64,
    pub total_channels: i64,
    pub total_programmes: i64,
    /// Opaque state the editor needs back (its start time and notify flag).
    #[serde(default)]
    pub context: Value,
}

// One rebuild per EPG while queued or running (`GenerateEpgCache`'s `$uniqueFor`): overlapping
// runs would clear each other's files
#[job(name = "epg.generate-cache", timeout = 120.minutes(), retry_for = 3.hours(), max_errors = 1, unique_for = 125.minutes())]
impl GenerateEpgCache {
    fn unique_id(&self) -> &str {
        &self.uuid
    }

    async fn handle(self) -> laravel::Result<()> {
        let stats = self.build().await?;

        tracing::info!(
            epg_id = self.epg_id,
            channels = stats.channels,
            programmes = stats.programmes,
            duplicates_removed = stats.duplicates_removed,
            "generated EPG cache"
        );

        self.finish(&stats).await
    }

    /// Stands in for `cacheEpgData()` returning false: the cache is marked as failed.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        cache_failed(self.epg_id, error, &self.timezone).await
    }
}

/// `EpgCacheService::DVR_PROGRESS_START`: with DVR, the parse reports up to here.
const DVR_PROGRESS_START: i64 = 60;

/// The editor's `GenerateEpgCache` job (the EPG sync's listener, the panel's Generate Cache and
/// the editor's cache commands): a merged EPG has no cache of its own, a missing XMLTV file fails
/// the cache, otherwise the EPG is marked as caching and its build (`GenerateEpgCache`)
/// queued. The editor's job was unique per EPG while queued or running, for up to its
/// `$uniqueFor`: a request while a build is under way is dropped (`building()`), and the build
/// is unique too.
#[derive(Queueable)]
pub struct StartEpgCache {
    pub uuid: String,
    #[serde(default)]
    pub notify: bool,
}

#[job(name = "epg.start-cache", timeout = 5.minutes(), tries = 2)]
impl StartEpgCache {
    async fn handle(self) -> laravel::Result<()> {
        let uuid = self.uuid.as_str();
        let epg = match uuid.parse::<laravel::str::Uuid>() {
            Ok(parsed) => Epg::query().filter(Epg::uuid_is(&parsed)).first().await?,
            Err(_) => None,
        };
        let Some(epg) = epg else {
            tracing::error!("EPG with UUID {uuid} not found for cache generation.");
            return Ok(());
        };
        let timezone = GeneralSettings::load().await?.timezone_name();
        if building(epg.id, &timezone).await? {
            tracing::info!("EPG {} is already caching, skipping this request.", epg.uuid);
            return Ok(());
        }
        let notify = self.notify;
        let now = app_time::to_second(app_time::now(&app_time::timezone(Some(&timezone))));
        // `microtime(true)` (the real clock, as the editor's finish reads it), for the build's duration
        let started_at = Timestamp::now().as_microsecond() as f64 / 1_000_000.0;

        if epg.is_merged.unwrap_or(false) {
            tracing::info!("Skipping cache generation for merged EPG {}.", epg.uuid);
            Epg::query()
                .filter(Epg::id.eq(epg.id))
                .update_values(
                    Values::new()
                        .set("status", "completed")
                        .set("is_cached", false)
                        .set("cache_progress", 0)
                        .set("processing_started_at", None::<Timestamp>)
                        .set("processing_phase", None::<String>)
                        .set("updated_at", now),
                )
                .await?;
            return Ok(());
        }

        Epg::query()
            .filter(Epg::id.eq(epg.id))
            .update_values(
                Values::new()
                    .set("status", "processing")
                    .set("processing_started_at", now)
                    .set("processing_phase", "cache")
                    .set("updated_at", now),
            )
            .await?;

        let Some(file) = source_file_path(&epg).await? else {
            return mark_failed(&epg, &timezone).await;
        };

        // `cacheBuildPlan()`
        let has_dvr = epg.has_dvr_enabled().await?;
        // `markCacheCleared()`
        Epg::query()
            .filter(Epg::id.eq(epg.id))
            .update_values(
                Values::new()
                    .set("is_cached", false)
                    .set("cache_meta", None::<Value>)
                    .set("cache_progress", 0)
                    .set("updated_at", now),
            )
            .await?;
        let uuid = epg.uuid.to_string();
        GenerateEpgCache {
            epg_id: epg.id,
            cache_root: storage::local_disk().join(format!("epg-cache/{uuid}")),
            uuid,
            file,
            timezone,
            progress_ceiling: if has_dvr { DVR_PROGRESS_START } else { 99 },
            total_channels: epg.channel_count.into(),
            total_programmes: epg.programme_count.into(),
            context: json!({ "has_dvr": has_dvr, "notify": notify, "started_at": started_at }),
        }
        .dispatch()
        .await?;
        Ok(())
    }
}

/// Whether the EPG's cache is being built: in its cache phase, started within the build's
/// unique lock (so a build lost before it could finish holds up the next for no longer).
async fn building(epg_id: i64, timezone: &str) -> laravel::Result<bool> {
    let since = app_time::instant()
        .checked_sub(laravel::time::SignedDuration::from_mins(BUILD_UNIQUE_MINUTES))
        .unwrap_or_else(|_| app_time::instant());
    let since = app_time::column(since, &app_time::timezone(Some(timezone)));
    laravel::db::table("epgs")
        .filter(
            col("id").eq(epg_id)
                & col("status").eq("processing")
                & col("processing_phase").eq("cache")
                & col("processing_started_at").gt(since),
        )
        .exists()
        .await
}

/// `EpgCacheService::sourceFilePath()`: the downloaded XMLTV (SchedulesDirect, or a URL),
/// else the upload, else a local path in the URL; `None` (logged) when it isn't there.
async fn source_file_path(epg: &Epg) -> laravel::Result<Option<PathBuf>> {
    let url = epg.url.as_deref().filter(|url| !strings::falsy(url));
    let upload = epg.upload_path().filter(|upload| !strings::falsy(upload));
    let path =
        if epg.source_type.as_deref() == Some("schedules_direct") || url.is_some_and(|url| url.starts_with("http")) {
            Some(storage::local_disk().join(format!("epg/{}/epg.xml", epg.uuid)))
        } else if let Some(upload) = upload
            .map(|upload| storage::local_disk().join(upload))
            .filter(|path| path.exists())
        {
            Some(upload)
        } else {
            epg.readable_local_path().await?
        };
    Ok(match path {
        Some(path) if path.exists() => Some(path),
        path => {
            let shown = path.map(|path| path.display().to_string()).unwrap_or_default();
            tracing::error!("EPG file not found: {shown}");
            None
        }
    })
}

/// `GenerateEpgCache::cacheFailed()`, as the editor's `EpgCacheGenerationFailed` ran it for a
/// failed rebuild: the error logged, the cache marked failed and the owner told to run it again.
pub async fn cache_failed(epg_id: i64, error: &laravel::Error, timezone: &str) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };
    tracing::error!("Failed to cache EPG data for {}: {error}", epg.name);
    mark_failed(&epg, timezone).await
}

/// `cacheFailed()`: the cache marked failed and the owner told to run it again.
async fn mark_failed(epg: &Epg, timezone: &str) -> laravel::Result<()> {
    // The status leaves processing, so the update always writes (with `updated_at`)
    let now = app_time::to_second(app_time::now(&app_time::timezone(Some(timezone))));
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "failed")
                .set("is_cached", false)
                .set("cache_progress", 100)
                .set("processing_started_at", None::<Timestamp>)
                .set("processing_phase", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    Notification::danger()
        .title(format!("Error creating cache for \"{}\"", epg.name))
        .body("Failed to generate cache. You can try to run the cache generation again manually from the EPG management page.")
        .send_to(epg.user_id)
        .await
}

impl GenerateEpgCache {
    /// `clearCache()`'s file half (the editor resets the EPG's cache fields before queueing),
    /// then the parse, reporting progress to the EPG while it runs.
    async fn build(&self) -> laravel::Result<cache::BuildStats> {
        for version in ["v2", "v1"] {
            let directory = self.cache_root.join(version);
            if directory.exists() {
                std::fs::remove_dir_all(&directory)?;
            }
        }
        let cache_dir = self.cache_root.join("v2");
        std::fs::create_dir_all(&cache_dir)?;

        let timezone = app_time::timezone(Some(&self.timezone));
        let options = BuildOptions {
            file: self.file.clone(),
            cache_dir,
            timezone: timezone.clone(),
            progress_ceiling: self.progress_ceiling,
            total_channels: self.total_channels,
            total_programmes: self.total_programmes,
        };

        let progress = Arc::new(AtomicI64::new(-1));
        let finished = Arc::new(AtomicBool::new(false));
        let parse = {
            let (progress, finished) = (Arc::clone(&progress), Arc::clone(&finished));
            async move {
                let built = task::spawn_blocking(move || {
                    let built = cache::build(&options, &progress);
                    finished.store(true, Ordering::Relaxed);
                    built
                })
                .await?;
                built.map_err(laravel::Error::msg)
            }
        };
        // Checks often so a finished parse isn't kept waiting; writes at most every 2 seconds
        let report = async {
            let mut reported = -1;
            let mut ticks = 0u32;
            while !finished.load(Ordering::Relaxed) {
                task::sleep(100.milliseconds()).await;
                ticks += 1;
                let current = progress.load(Ordering::Relaxed);
                if ticks.is_multiple_of(20) && current > reported {
                    let epg = Epg::query().filter(Epg::id.eq(self.epg_id));
                    update!(epg {
                        cache_progress: current as f64,
                        updated_at: Some(app_time::now(&timezone)),
                    })
                    .await?;
                    reported = current;
                }
            }
            Ok::<_, laravel::Error>(())
        };

        let (stats, ()) = task::try_join!(parse, report)?;
        Ok(stats)
    }
}

impl GenerateEpgCache {
    /// The editor's `EpgCacheGenerated`: the metadata, then the DVR programmes from the store
    /// just written (they complete the cache) or the completion. A failure here fails the cache.
    async fn finish(&self, stats: &cache::BuildStats) -> laravel::Result<()> {
        let Some(epg) = Epg::query().filter(Epg::id.eq(self.epg_id)).first().await? else {
            return Ok(());
        };
        if stats.duplicates_removed > 0 {
            tracing::info!(
                "Removed {} exact duplicate programmes from EPG cache for {}",
                stats.duplicates_removed,
                epg.name
            );
        }
        let has_dvr = self.context.get("has_dvr").and_then(Value::as_bool).unwrap_or(false);
        let timezone = app_time::timezone(Some(&self.timezone));

        let finished = async {
            finish_cache_build(&epg, &self.cache_root, stats, has_dvr, &timezone).await?;
            if has_dvr {
                let cache_dir = self.cache_root.join(CACHE_VERSION);
                let store = cache_dir.join(PROGRAMMES_DB_FILE);
                // `getProgrammeStorePath()`
                if cache_dir.join(METADATA_FILE).exists() && store.exists() {
                    PopulateDvrProgrammes {
                        epg_id: epg.id,
                        store,
                        timezone: self.timezone.clone(),
                        estimated_total: stats.programmes as i64,
                        context: self.context.clone(),
                    }
                    .dispatch()
                    .await?;
                    return Ok(true);
                }
                tracing::warn!("No programme store to populate DVR programmes from for {}", epg.name);
                finish_dvr_population(epg.id, &timezone).await?;
            }
            Ok::<_, laravel::Error>(false)
        };
        match finished.await {
            Ok(true) => Ok(()),
            Ok(false) => cache_generated(epg.id, &self.context, &timezone).await,
            Err(error) => cache_failed(epg.id, &error, &self.timezone).await,
        }
    }
}

/// `EpgCacheService::CACHE_VERSION`, `METADATA_FILE` and `PROGRAMMES_DB_FILE`.
const CACHE_VERSION: &str = "v2";
const METADATA_FILE: &str = "metadata.json";
const PROGRAMMES_DB_FILE: &str = "programmes.sqlite";

/// `EpgCacheService::finishCacheBuild()`: `metadata.json`, and the EPG flagged as cached with
/// its counts.
async fn finish_cache_build(
    epg: &Epg,
    cache_root: &std::path::Path,
    stats: &cache::BuildStats,
    has_dvr: bool,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<()> {
    let metadata = json!({
        "cache_created": Timestamp::now().as_second(),
        "cache_version": CACHE_VERSION,
        "epg_uuid": epg.uuid.to_string(),
        "total_channels": stats.channels,
        "total_programmes": stats.programmes,
        "programme_date_range": stats.date_range,
    });
    let cache_dir = cache_root.join(CACHE_VERSION);
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::write(cache_dir.join(METADATA_FILE), pretty_json(&metadata))?;

    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("is_cached", true)
                .set("cache_progress", if has_dvr { DVR_PROGRESS_START } else { 100 })
                .set("cache_meta", metadata.clone())
                .set("channel_count", stats.channels as i64)
                .set("programme_count", stats.programmes as i64)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;
    tracing::debug!(metadata = %metadata, "EPG cache generated successfully");
    Ok(())
}

/// `json_encode($value, JSON_PRETTY_PRINT)`: four-space indents.
fn pretty_json(value: &Value) -> Vec<u8> {
    use serde::Serialize;
    let mut out = Vec::new();
    let mut serializer =
        serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b"    "));
    value.serialize(&mut serializer).expect("JSON values serialize");
    out
}

/// `EpgCacheService::finishDvrPopulation()`: the cache's progress completed.
pub async fn finish_dvr_population(epg_id: i64, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<()> {
    Epg::query()
        .filter(Epg::id.eq(epg_id))
        .update_values(
            Values::new()
                .set("cache_progress", 100)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;
    Ok(())
}

/// `GenerateEpgCache::cacheGenerated()`: the cache completed (timed from the context's
/// `started_at`), the playlists' cached EPG files cleared, their DVR rules rescanned, the owner
/// told when `notify` asks for it, and the `epg.cache.generated` plugin hook fired.
pub async fn cache_generated(
    epg_id: i64,
    context: &Value,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };
    let started_at = context.get("started_at").and_then(Value::as_f64).unwrap_or(0.0);
    let duration = Timestamp::now().as_microsecond() as f64 / 1_000_000.0 - started_at;
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "completed")
                .set("is_cached", true)
                .set("cache_progress", 100)
                .set("cache_time", duration)
                .set("processing_started_at", None::<Timestamp>)
                .set("processing_phase", None::<String>)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;

    // Cleared after the new cache is in, so the old files are served during the rebuild
    let playlists = epg.all_playlists().await?;
    for (table, id) in &playlists {
        crate::playlist::output::epg::bulk_delete_cache_files(&[(table, &[*id])]).await?;
    }
    dispatch_dvr_rescan(&playlists).await?;

    if context.get("notify").and_then(Value::as_bool).unwrap_or(false) {
        Notification::success()
            .title(format!("EPG cache created for \"{}\"", epg.name))
            .body(format!(
                "Cache generated successfully in {} seconds",
                numbers::float_to_string(numbers::round(duration, 2))
            ))
            .send_to(epg.user_id)
            .await?;
    }

    let playlist_ids: Vec<i64> = playlists.iter().map(|(_, id)| *id).collect();
    crate::support::plugin_hooks::dispatch(
        "epg.cache.generated",
        epg.user_id,
        json!({ "epg_id": epg.id, "playlist_ids": playlist_ids, "user_id": epg.user_id }),
        json!({ "user_id": epg.user_id, "dry_run": false }),
    )
    .await
}

/// `GenerateEpgCache::dispatchDvrRescan()`: a DVR deep scan scoped to the playlists that use
/// the guide, unless one for them is already queued (`RustWorker::deepScanDvr()`).
async fn dispatch_dvr_rescan(playlists: &[(&str, i64)]) -> laravel::Result<()> {
    use crate::xtream::features::{dvr_enabled, proxy_integration_enabled};
    if !proxy_integration_enabled() || !dvr_enabled() {
        return Ok(());
    }
    let ids = |table: &str| -> Vec<i64> {
        playlists
            .iter()
            .filter(|(owner, _)| *owner == table)
            .map(|(_, id)| *id)
            .collect()
    };
    let owners = crate::dvr::scheduler::Owners {
        playlist_ids: ids("playlists"),
        custom_playlist_ids: ids("custom_playlists"),
        merged_playlist_ids: ids("merged_playlists"),
    };
    if owners.is_empty() {
        return Ok(());
    }
    super::DvrDeepScan {
        playlist_ids: owners.playlist_ids,
        custom_playlist_ids: owners.custom_playlist_ids,
        merged_playlist_ids: owners.merged_playlist_ids,
    }
    .dispatch()
    .on_queue(crate::config::dvr_queue_name())
    .await?;
    Ok(())
}
