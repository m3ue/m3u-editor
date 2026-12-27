use std::path::PathBuf;

use laravel::db::{self, Values, col};
use laravel::queue::{Queueable, job};
use laravel::time::{Timestamp, ToSpan};
use laravel::{str, task};
use serde_json::json;

use crate::epg::schedules_direct::{self, SdError};
use crate::epg::{import, merge};
use crate::jobs::ImportEpgChannels;
use crate::models::{Epg, EpgChannel};
use crate::notifications::Notification;
use crate::playlist::import::provider::Provider;
use crate::playlist::sync_listener::{self, Synced};
use crate::playlist::{sync_reset, xtream_connection};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, network_guard, numbers, storage, strings};

/// `ProcessEpgImport::$userAgent`: the default when the EPG sets none.
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";

/// The editor's `ProcessEpgImport`: an EPG's XMLTV resolved (downloaded, uploaded or a local
/// path) and its channels imported (`ImportEpgChannels`), or a merged EPG's guide built from
/// its sources, or a SchedulesDirect EPG's guide synced (on its single-process queue).
#[derive(Queueable)]
pub struct ProcessEpgImport {
    pub epg_id: i64,
    /// Import even while the EPG is processing, or has auto sync off.
    #[serde(default)]
    pub force: bool,
    /// When the import was queued (`microtime(true)`), for its reset guard.
    pub queued_at: f64,
    /// Already on the SchedulesDirect queue (the editor's constructor routed it there).
    #[serde(default)]
    pub schedules_direct_queue: bool,
}

#[job(name = "epg.process-import", tries = 1, timeout = 60.minutes())]
impl ProcessEpgImport {
    async fn handle(self) -> laravel::Result<()> {
        // `SkipIfSyncReset`
        if self.was_reset().await? {
            return Ok(());
        }
        let Some(epg) = Epg::find(self.epg_id).await? else {
            return Ok(());
        };
        let schedules_direct = epg.source_type.as_deref() == Some("schedules_direct");
        if epg.is_schedules_direct_disabled() {
            tracing::info!(
                epg_id = epg.id,
                name = epg.name,
                "ProcessEpgImport: SchedulesDirect is disabled, skipping sync"
            );
            return Ok(());
        }
        // SchedulesDirect syncs share one external account, and running more than one at a
        // time gets it blocked, so they run on a single-process queue
        if schedules_direct && !self.schedules_direct_queue {
            Self {
                schedules_direct_queue: true,
                ..self
            }
            .dispatch()
            .on_queue(crate::config::schedules_direct_queue_name())
            .await?;
            return Ok(());
        }

        if !self.force {
            if epg.processing {
                tracing::info!(
                    epg_id = epg.id,
                    name = epg.name,
                    "ProcessEpgImport: EPG is currently processing, skipping refresh"
                );
                return Ok(());
            }
            if !epg.auto_sync && epg.synced.is_some() {
                return Ok(());
            }
        }

        let timezone_name = GeneralSettings::load().await?.timezone_name();
        let timezone = app_time::timezone(Some(&timezone_name));
        let now = app_time::to_second(app_time::now(&timezone));
        Epg::query()
            .filter(Epg::id.eq(epg.id))
            .update_values(
                Values::new()
                    .set("processing", true)
                    .set("status", "processing")
                    .set("processing_started_at", now)
                    .set("processing_phase", "import")
                    .set("errors", None::<String>)
                    .set("progress", 0)
                    .set("updated_at", now),
            )
            .await?;
        let started_at = microtime();

        if epg.is_merged.unwrap_or(false) {
            return self.merged(&epg, started_at, &timezone).await;
        }
        if schedules_direct {
            return self.schedules_direct(&epg, started_at, &timezone_name).await;
        }

        // A fresh URL download that hasn't replaced the guide file yet
        let mut download = None;
        let imported = self.import(&epg, started_at, &timezone_name, &mut download).await;
        // Drop a download that never became the guide file (failed, truncated or not XMLTV)
        if let Some(download) = download {
            storage_disk()?.delete(&download).await?;
        }
        if let Err(error) = imported {
            // The reset left the EPG ready for the next sync
            if self.was_reset().await? {
                return Ok(());
            }
            import::fail_import(epg.id, &error.to_string(), &timezone).await?;
        }
        Ok(())
    }
}

impl ProcessEpgImport {
    /// Whether the EPG was reset since this import was queued.
    async fn was_reset(&self) -> laravel::Result<bool> {
        let reset = sync_reset::was_reset("Epg", self.epg_id, self.queued_at).await?;
        if reset {
            tracing::info!(epg_id = self.epg_id, "Skipping EPG import: its sync was reset");
        }
        Ok(reset)
    }

    /// The XMLTV file resolved and its channel import queued. `download` holds a URL download
    /// until the import takes it over.
    async fn import(
        &self,
        epg: &Epg,
        started_at: f64,
        timezone_name: &str,
        download: &mut Option<String>,
    ) -> laravel::Result<()> {
        let timezone = app_time::timezone(Some(timezone_name));
        let url = epg.url.as_deref().filter(|url| !strings::falsy(url));
        let file = match url {
            Some(url) if url.starts_with("http") => {
                let disk = storage_disk()?;
                disk.make_directory(&epg.folder_path()).await?;
                // Downloaded next to the guide file, which it only replaces once the import has
                // found channels in it, so a bad download never overwrites the last good guide.
                // A file per import, so one that was reset can't delete the next one's
                remove_stale_downloads(&storage::local_disk().join(epg.folder_path()));
                let path = format!("{}.{}.download", epg.file_path(), str::uuid7());
                let absolute = storage::local_disk().join(&path);
                *download = Some(path.clone());
                let provider = Provider {
                    user_agent: epg
                        .user_agent
                        .clone()
                        .filter(|agent| !strings::falsy(agent))
                        .unwrap_or_else(|| USER_AGENT.into()),
                    verify_tls: !epg.disable_ssl_verification,
                    throttle: xtream_connection::provider_throttle(&GeneralSettings::load().await?),
                    reach_private: network_guard::sources_reach_private(epg.user_id).await?,
                };
                let status = provider
                    .download(
                        &url.replace(' ', "%20"),
                        &absolute,
                        crate::config::editor().epg_download_timeout(),
                    )
                    .await
                    .map_err(|failed| laravel::Error::msg(failed.message))?;
                // `$response->ok()`: a 200 only
                (status == 200 && absolute.exists()).then_some(absolute)
            }
            _ => {
                let upload = epg
                    .upload_path()
                    .filter(|upload| !strings::falsy(upload))
                    .map(|upload| storage::local_disk().join(upload))
                    .filter(|path| path.exists());
                match upload {
                    Some(upload) => Some(upload),
                    None => epg.readable_local_path().await?,
                }
            }
        };

        if self.was_reset().await? {
            return Ok(());
        }
        set_progress(epg.id, 5, &timezone).await?;
        let Some(file) = file else {
            return Err(laravel::Error::msg(
                "Invalid EPG file. Unable to read or download your EPG file. Please check the URL or uploaded file and try again.",
            ));
        };

        set_progress(epg.id, 10, &timezone).await?;
        ImportEpgChannels {
            epg_id: epg.id,
            file,
            timezone: Some(timezone_name.to_owned()),
            context: json!({ "download_path": download.as_deref(), "queued_at": self.queued_at, "started_at": started_at }),
        }
        .dispatch()
        .await?;
        // The import owns the download now: it becomes the guide file or is dropped
        *download = None;
        Ok(())
    }
}

impl ProcessEpgImport {
    /// The SchedulesDirect sync (unless the guide is under 10 minutes old and the import isn't
    /// forced), then its channel import. A login limit or backoff fails it with one actionable
    /// notification and no resync ladder, which is what exhausts the provider's daily limit.
    async fn schedules_direct(&self, epg: &Epg, started_at: f64, timezone_name: &str) -> laravel::Result<()> {
        let timezone = app_time::timezone(Some(timezone_name));
        let synced = self.sync_schedules_direct(epg, started_at, timezone_name).await;
        // The account's own cooldowns are already recorded
        if synced.is_err() && self.was_reset().await? {
            return Ok(());
        }
        match synced {
            Ok(()) | Err(SdError::Reset) => Ok(()),
            Err(SdError::RateLimited(limit)) => {
                tracing::warn!(
                    "SchedulesDirect paused for \"{}\" ({}); cooldown until {}",
                    epg.name,
                    limit.reason.as_str(),
                    limit
                        .retry_at
                        .to_zoned_datetime(timezone.clone())
                        .strftime("%Y-%m-%dT%H:%M:%S%:z")
                );
                // Server and unrecognised errors are real failures, so they keep the danger
                // notification and the opt-in resync; limits are a warning
                let failure = matches!(
                    limit.reason,
                    schedules_direct::Reason::ServerError | schedules_direct::Reason::LoginFailed
                );
                fail_schedules_direct(
                    epg,
                    &limit.user_title(&epg.name),
                    &limit.user_message(),
                    failure,
                    &timezone,
                )
                .await?;
                if failure {
                    import::schedule_resync_if_needed(epg.id, Some(limit.retry_at), &timezone).await?;
                }
                Ok(())
            }
            Err(SdError::AuthBlocked { message, code }) => {
                tracing::warn!(
                    "SchedulesDirect login rejected for \"{}\" (code {code}); scheduled syncs stopped",
                    epg.name
                );
                let title = format!("SchedulesDirect login rejected for \"{}\"", epg.name);
                fail_schedules_direct(epg, &title, &message, false, &timezone).await
            }
            Err(error) => import::fail_import(epg.id, &error.to_string(), &timezone).await,
        }
    }

    async fn sync_schedules_direct(&self, epg: &Epg, started_at: f64, timezone_name: &str) -> Result<(), SdError> {
        let timezone = app_time::timezone(Some(timezone_name));
        if !epg.has_schedules_direct_credentials() {
            return Err(SdError::failed(
                "Invalid SchedulesDirect credentials. Unable to get results from the API. Please check the credentials and try again.",
            ));
        }
        Notification::info()
            .title("Starting SchedulesDirect Data Sync")
            .body(format!("SchedulesDirect Data Sync started for EPG \"{}\".", epg.name))
            .send_to(epg.user_id)
            .await?;

        let guide = storage::local_disk().join(epg.file_path());
        // Unless forced, a guide written in the last 10 minutes isn't synced again
        let recent = !self.force
            && std::fs::metadata(&guide)
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| modified.elapsed().map_or(true, |age| age.as_secs() < 600));
        if !recent {
            schedules_direct::Client::new(epg.clone(), timezone.clone())
                .queued_at(self.queued_at)
                .sync()
                .await?;
        }
        if self.was_reset().await? {
            return Err(SdError::Reset);
        }

        let completed_in = numbers::round(microtime() - started_at, 2);
        Notification::success()
            .title("SchedulesDirect Data Synced")
            .body(format!(
                "SchedulesDirect Data Synced successfully for EPG \"{}\". Completed in {} seconds. Now parsing data and generating EPG cache...",
                epg.name,
                numbers::float_to_string(completed_in)
            ))
            .send_to(epg.user_id)
            .await?;

        set_progress(epg.id, 5, &timezone).await?;
        if !guide.exists() {
            return Err(SdError::failed(
                "Invalid EPG file. Unable to read or download your EPG file. Please check the URL or uploaded file and try again.",
            ));
        }
        set_progress(epg.id, 10, &timezone).await?;
        ImportEpgChannels {
            epg_id: epg.id,
            file: guide,
            timezone: Some(timezone_name.to_owned()),
            context: json!({ "download_path": None::<String>, "queued_at": self.queued_at, "started_at": started_at }),
        }
        .dispatch()
        .await?;
        Ok(())
    }
}

/// `failSchedulesDirectSync()`: one notification (a warning, or danger for real failures)
/// and no resync; the caller decides whether a retry is allowed.
async fn fail_schedules_direct(
    epg: &Epg,
    title: &str,
    error: &str,
    danger: bool,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<()> {
    let notification = || {
        if danger {
            Notification::danger()
        } else {
            Notification::warning()
        }
    };
    notification().title(title).body(error).broadcast(epg.user_id).await;
    notification()
        .title(title)
        .body(error)
        .send_to_database(epg.user_id)
        .await?;

    let now = app_time::to_second(app_time::now(timezone));
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "failed")
                .set("synced", now)
                .set("errors", error)
                .set("progress", 100)
                .set("processing", false)
                .set("processing_started_at", None::<Timestamp>)
                .set("processing_phase", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    sync_listener::completed(Synced::Epg, epg.id, None).await
}

impl ProcessEpgImport {
    /// `ProcessEpgImport::processMergedEpg()`: the guide rebuilt from the sources, then the EPG
    /// synced (no channels of its own; its maps read the sources'), or failed keeping the old guide.
    async fn merged(&self, epg: &Epg, started_at: f64, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<()> {
        let sources: Vec<i64> = db::table("merged_epg_epg")
            .join("epgs", col("epgs.id").eq(col("merged_epg_epg.epg_id")))
            .filter(
                col("merged_epg_epg.merged_epg_id").eq(epg.id)
                    & col("epgs.id").ne(epg.id)
                    & col("epgs.is_merged").eq(false),
            )
            .order_by("merged_epg_epg.sort_order")
            .pluck("epgs.id")
            .await?;
        let mut paths = Vec::new();
        for id in &sources {
            if let Some(source) = Epg::find(*id).await?
                && let Some(path) = source_file_path(&source).await?
            {
                paths.push(path);
            }
        }

        let built = if sources.is_empty() {
            None
        } else {
            self.build_merged_file(epg, paths).await?
        };
        if self.was_reset().await? {
            return Ok(());
        }
        let now = app_time::to_second(app_time::now(timezone));
        let Some(built) = built else {
            let error = if sources.is_empty() {
                "Invalid merged EPG configuration. Please ensure you selected at least 2 valid source EPGs and try again."
            } else {
                "Unable to build merged EPG. Ensure the selected sources have readable, valid XMLTV files and try again. The existing merged guide was kept."
            };
            let title = format!("Error processing \"{}\"", epg.name);
            Notification::danger()
                .title(&title)
                .body(error)
                .send_to(epg.user_id)
                .await?;
            Epg::query()
                .filter(Epg::id.eq(epg.id))
                .update_values(
                    Values::new()
                        .set("status", "failed")
                        .set("synced", now)
                        .set("errors", error)
                        .set("progress", 100)
                        .set("processing", false)
                        .set("processing_started_at", None::<Timestamp>)
                        .set("processing_phase", None::<String>)
                        .set("updated_at", now),
                )
                .await?;
            return sync_listener::completed(Synced::Epg, epg.id, None).await;
        };

        EpgChannel::query()
            .filter(EpgChannel::epg_id.eq(epg.id))
            .delete()
            .await?;
        let completed_in = microtime() - started_at;
        Epg::query()
            .filter(Epg::id.eq(epg.id))
            .update_values(
                Values::new()
                    .set("status", "completed")
                    .set("synced", now)
                    .set("errors", None::<String>)
                    .set("progress", 100)
                    .set("processing", false)
                    .set("processing_started_at", None::<Timestamp>)
                    .set("processing_phase", None::<String>)
                    .set("sync_time", completed_in)
                    .set("channel_count", built.channel_count as i64)
                    .set("programme_count", built.programme_count as i64)
                    .set("updated_at", now),
            )
            .await?;
        Notification::success()
            .title("EPG Synced")
            .body(format!(
                "\"{}\" has been synced successfully. Import completed in {} seconds.",
                epg.name,
                numbers::float_to_string(numbers::round(completed_in, 2))
            ))
            .send_to(epg.user_id)
            .await?;

        import::rerun_recurring_maps(epg.id).await?;
        sync_listener::completed(Synced::Epg, epg.id, None).await
    }

    /// `buildMergedEpgFile()`: written beside the guide file, which it replaces only when the
    /// merge succeeded and its sync wasn't reset meanwhile.
    async fn build_merged_file(&self, epg: &Epg, sources: Vec<PathBuf>) -> laravel::Result<Option<merge::Merged>> {
        storage_disk()?.make_directory(&epg.folder_path()).await?;
        let temporary = storage::local_disk().join(format!("{}.{}.tmp", epg.file_path(), str::uuid7()));
        let guide = storage::local_disk().join(epg.file_path());
        let root_url = crate::support::url::console_root();
        let writing = temporary.clone();
        let written = task::spawn_blocking(move || {
            std::fs::File::create(&writing).and_then(|file| {
                let mut output = std::io::BufWriter::new(file);
                merge::build(&sources, &mut output, &root_url)
            })
        })
        .await?;
        let moved = match written {
            Ok(Some(merged)) if !self.was_reset().await? => std::fs::rename(&temporary, &guide).ok().map(|()| merged),
            _ => None,
        };
        let _ = std::fs::remove_file(&temporary);
        Ok(moved)
    }
}

/// Downloads an interrupted import left behind (an import runs for an hour at most).
fn remove_stale_downloads(folder: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age.as_secs() > 24 * 3600));
        if stale && entry.file_name().to_string_lossy().ends_with(".download") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `resolveEpgSourceFilePath()`: a source EPG's guide file (its download, else its upload,
/// else a local path in its URL), when it exists.
async fn source_file_path(source: &Epg) -> laravel::Result<Option<PathBuf>> {
    let url = source.url.as_deref().filter(|url| !strings::falsy(url));
    if source.is_merged.unwrap_or(false)
        || source.source_type.as_deref() == Some("schedules_direct")
        || url.is_some_and(|url| url.starts_with("http"))
    {
        let path = storage::local_disk().join(source.file_path());
        return Ok(path.exists().then_some(path));
    }
    if let Some(upload) = source
        .upload_path()
        .filter(|upload| !strings::falsy(upload))
        .map(|upload| storage::local_disk().join(upload))
        .filter(|path| path.exists())
    {
        return Ok(Some(upload));
    }
    Ok(source.readable_local_path().await?.filter(|path| path.exists()))
}

async fn set_progress(epg_id: i64, progress: i64, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<()> {
    Epg::query()
        .filter(Epg::id.eq(epg_id))
        .update_values(
            Values::new()
                .set("progress", progress)
                .set("updated_at", app_time::to_second(app_time::now(timezone))),
        )
        .await?;
    Ok(())
}

fn storage_disk() -> laravel::Result<laravel::storage::Disk> {
    laravel::storage::disk("local")
}

/// `microtime(true)`.
fn microtime() -> f64 {
    Timestamp::now().as_microsecond() as f64 / 1_000_000.0
}

impl ProcessEpgImport {
    /// Queued as the editor's constructor did: a forced or scheduled import, timed now for its
    /// reset guard.
    pub fn new(epg_id: i64, force: bool) -> Self {
        Self {
            epg_id,
            force,
            queued_at: microtime(),
            schedules_direct_queue: false,
        }
    }

    /// A forced re-import in `delay_seconds` (`queueResync()`).
    pub async fn queue_resync(epg_id: i64, delay_seconds: i64) -> laravel::Result<()> {
        Self::new(epg_id, true)
            .dispatch()
            .delay(delay_seconds.seconds())
            .await?;
        Ok(())
    }
}
