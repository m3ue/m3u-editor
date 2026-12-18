use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::dvr::retention::{self, Options};
use crate::support::app_time;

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

// ShouldBeUnique: a run queued or under way covers this one
#[job(name = "dvr.retention", tries = 1, timeout = 5.minutes(), unique_for = 5.minutes())]
impl EnforceDvrRetention {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = retention::run_all(&self.options, &timezone).await;

        match outcome {
            Ok(missing) => retention::notify_files_missing(&missing).await,
            Err(error) => {
                tracing::error!("DVR retention failed: {error}");
                Ok(())
            }
        }
    }
}
