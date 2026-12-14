use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::dvr::retention::{self, Options};
use crate::support::{app_time, lock::RedisLock};

/// Queued by the editor's hourly `DvrRetentionCleanup` in place of
/// `DvrRetentionService::runAll()`, with its "recordings missing" notifications.
#[derive(Queueable)]
pub struct EnforceDvrRetention {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "dvr.retention", tries = 1, timeout = 5.minutes())]
impl EnforceDvrRetention {
    async fn handle(self) -> laravel::Result<()> {
        // ShouldBeUnique: a run already under way covers this one
        let Some(lock) = RedisLock::acquire("dvr-retention", 300).await? else {
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = retention::run_all(&self.options, &timezone).await;
        lock.release().await?;

        match outcome {
            Ok(missing) => retention::notify_files_missing(&missing).await,
            Err(error) => {
                tracing::error!("DVR retention failed: {error}");
                Ok(())
            }
        }
    }
}
