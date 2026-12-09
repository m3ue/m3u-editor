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
use crate::support::{app_time, callbacks, lock::RedisLock};

/// Longer than a rebuild may take (the job's timeout), so a crashed worker can't hold it forever.
const LOCK_SECONDS: u64 = 125 * 60;

/// Queued by the editor's `GenerateEpgCache` (when `RUST_WORKER_ENABLED=true`) in place of
/// `EpgCacheService::cacheEpgData()`'s XMLTV parse. The editor finishes the cache (metadata,
/// DVR programmes, notifications) when the outcome comes back on its `import` queue.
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

/// `GenerateEpgCache::cacheFailed()`, as the editor's `EpgCacheGenerationFailed` ran it for a
/// failed rebuild: the error logged, the cache marked failed and the owner told to run it again.
pub async fn cache_failed(epg_id: i64, error: &laravel::Error, timezone: &str) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };
    tracing::error!("Failed to cache EPG data for {}: {error}", epg.name);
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
