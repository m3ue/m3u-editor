use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use laravel::db::Values;
use laravel::model::update;
use laravel::queue::{Attempt, Queueable, job};
use laravel::task;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use crate::epg::cache::{self, BuildOptions};
use crate::models::Epg;
use crate::notifications::Notification;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, callbacks, lock::RedisLock, storage, strings};

/// Longer than a rebuild may take (the job's timeout), so a crashed worker can't hold it forever.
const LOCK_SECONDS: u64 = 125 * 60;

/// Queued by the editor's `GenerateEpgCache` (when `RUST_WORKER_ENABLED=true`) in place of
/// `EpgCacheService::cacheEpgData()`'s XMLTV parse, and by the worker's `StartEpgCache`. The
/// editor finishes the cache (metadata, DVR programmes, notifications) when the outcome comes
/// back on its `import` queue.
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

#[job(name = "epg.generate-cache", timeout = 120.minutes(), retry_for = 3.hours(), max_errors = 1)]
impl GenerateEpgCache {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // One rebuild per EPG: overlapping runs would clear each other's files
        let Some(lock) = RedisLock::acquire(format!("epg-cache-build:{}", self.uuid), LOCK_SECONDS).await? else {
            attempt.release(30.seconds());
            return Ok(());
        };

        let outcome = self.build().await;
        lock.release().await?;
        let stats = outcome?;

        tracing::info!(
            epg_id = self.epg_id,
            channels = stats.channels,
            programmes = stats.programmes,
            duplicates_removed = stats.duplicates_removed,
            "generated EPG cache"
        );

        callbacks::push(
            "import",
            "App\\Jobs\\RustWorker\\EpgCacheGenerated@handle",
            json!({ "epg_id": self.epg_id, "stats": stats, "context": self.context }),
        )
        .await
    }

    /// Stands in for `cacheEpgData()` returning false: the cache is marked as failed.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        cache_failed(self.epg_id, error, &self.timezone).await
    }
}

/// `EpgCacheService::DVR_PROGRESS_START`: with DVR, the parse reports up to here.
const DVR_PROGRESS_START: i64 = 60;

/// The editor's `GenerateEpgCache` job, queued by the worker (the EPG sync's listener and the
/// panel's Generate Cache): a merged EPG has no cache of its own, a missing XMLTV file fails
/// the cache, otherwise the EPG is marked as caching and its build (`GenerateEpgCache`)
/// queued. The editor's job was unique per EPG until it ran; a duplicate here marks the EPG
/// as caching again, and the build's lock keeps the two builds apart.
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
            Ok(parsed) => Epg::query().filter(Epg::uuid.eq(parsed)).first().await?,
            Err(_) => None,
        };
        let Some(epg) = epg else {
            tracing::error!("EPG with UUID {uuid} not found for cache generation.");
            return Ok(());
        };
        let notify = self.notify;
        let timezone = GeneralSettings::load().await?.timezone_name();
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

        let Some(file) = source_file_path(&epg) else {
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

/// `EpgCacheService::sourceFilePath()`: the downloaded XMLTV (SchedulesDirect, or a URL),
/// else the upload, else a local path in the URL; `None` (logged) when it isn't there.
fn source_file_path(epg: &Epg) -> Option<PathBuf> {
    let url = epg.url.as_deref().filter(|url| !strings::falsy(url));
    let upload = epg.uploads.as_deref().filter(|upload| !strings::falsy(upload));
    let path =
        if epg.source_type.as_deref() == Some("schedules_direct") || url.is_some_and(|url| url.starts_with("http")) {
            Some(storage::local_disk().join(format!("epg/{}/epg.xml", epg.uuid)))
        } else if let Some(upload) = upload
            .map(|upload| storage::local_disk().join(upload))
            .filter(|path| path.exists())
        {
            Some(upload)
        } else {
            url.map(PathBuf::from)
        };
    match path {
        Some(path) if path.exists() => Some(path),
        path => {
            let shown = path.map(|path| path.display().to_string()).unwrap_or_default();
            tracing::error!("EPG file not found: {shown}");
            None
        }
    }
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
