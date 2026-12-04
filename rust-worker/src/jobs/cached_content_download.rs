use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::cached_content::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued (on the worker's `-cache` queue) by the editor's `DownloadCachedContentFile` once it
/// claimed the row and took its playlist's download lock. The editor's
/// `CachedContentDownloaded` releases the lock, and queues another attempt after a failure
/// its job would have retried.
#[derive(Queueable)]
pub struct DownloadCachedContent {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

// The download keeps to the editor's 1-hour job timeout itself, and reports running past it
#[job(name = "cache.download", tries = 1, timeout = 65.minutes())]
impl DownloadCachedContent {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let (method, result) = match cached_content::download(&self.options, &timezone).await {
            Ok(outcome) => ("handle", json!(outcome)),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\CachedContentDownloaded@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
