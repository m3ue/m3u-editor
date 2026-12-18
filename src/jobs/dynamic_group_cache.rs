use laravel::queue::{Queueable, job};

use crate::media::cached_content_dispatch;
use crate::support::app_time;
use crate::support::php_cache::CacheLock;

/// `QueueDynamicGroupCacheDownloads`' unique id, under Laravel's unique job lock prefix.
fn unique_lock(dynamic_group_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\QueueDynamicGroupCacheDownloads:{dynamic_group_id}")
}

/// How long a queued run holds its lock. The editor's job held it until it ran; this lapses
/// after an hour so a lost job can't stop the group's auto-cache for good.
const UNIQUE_SECONDS: u64 = 3600;

/// The editor's `QueueDynamicGroupCacheDownloads`: a dynamic group's auto-cache queued after
/// its membership was refreshed. It only creates rows and queues downloads, so it runs on the
/// default queue rather than the cache workers tied up by downloads. Unique per group until it
/// starts, so repeated refreshes don't stack up.
#[derive(Queueable)]
pub struct QueueDynamicGroupCacheDownloads {
    pub dynamic_group_id: i64,
}

#[job(name = "cache.dynamic-group", tries = 1, timeout = 10.minutes())]
impl QueueDynamicGroupCacheDownloads {
    async fn handle(self) -> laravel::Result<()> {
        // Unique until processing: a refresh from here on queues another run
        CacheLock::force_release(&unique_lock(self.dynamic_group_id)).await;
        let counts =
            cached_content_dispatch::dispatch_for_dynamic_group(self.dynamic_group_id, &app_time::timezone(None))
                .await?;
        // No notification per refresh: Cached Downloads shows the rows
        if let Some(counts) = counts {
            tracing::info!(
                dynamic_group_id = self.dynamic_group_id,
                counts = %counts.to_json(),
                "QueueDynamicGroupCacheDownloads: dispatched"
            );
        }
        Ok(())
    }
}

impl QueueDynamicGroupCacheDownloads {
    /// The group's auto-cache queued, unless a run is already waiting.
    pub async fn queue(dynamic_group_id: i64) -> laravel::Result<()> {
        if CacheLock::try_acquire(&unique_lock(dynamic_group_id), UNIQUE_SECONDS)
            .await
            .is_some()
        {
            Self { dynamic_group_id }.dispatch().await?;
        }
        Ok(())
    }

    /// The run's lock released, so the next refresh queues again.
    pub async fn forget_lock(dynamic_group_id: i64) {
        CacheLock::force_release(&unique_lock(dynamic_group_id)).await;
    }
}
