use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::dvr::retention::{self as dvr_retention, Options};
use crate::support::lock::RedisLock;
use crate::support::{app_time, callbacks};

/// Queued by the editor's hourly `DvrRetentionCleanup` in place of
/// `DvrRetentionService::runAll()`. The editor's `DvrRetentionEnforced` sends the "recordings
/// missing" notifications.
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
        let outcome = dvr_retention::run_all(&self.options, &timezone).await;
        lock.release().await?;

        let (method, result) = match outcome {
            Ok(missing) => ("handle", json!({"missing": missing})),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\DvrRetentionEnforced@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
