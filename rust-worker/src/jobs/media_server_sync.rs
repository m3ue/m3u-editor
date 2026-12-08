use std::time::Duration;

use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::server_sync::{self, Options};
use crate::support::{app_time, callbacks, lock::RedisLock};

/// `config('dev.media_server_sync_timeout')`'s cap, in seconds.
const MAX_TIMEOUT_SECONDS: u64 = 125 * 60;

/// Queued by the editor's `SyncMediaServer` once it set the integration's playlist up: the
/// connection test, the library check and the sync (an AIOStreams sync only reads the
/// manifest). The editor's `MediaServerSynced` finishes the sync.
#[derive(Queueable)]
pub struct SyncMediaServer {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    /// `config('dev.media_server_sync_timeout')`, in seconds.
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "media-server.sync", tries = 1, timeout = 126.minutes())]
impl SyncMediaServer {
    async fn handle(self) -> laravel::Result<()> {
        let timeout = self.timeout.unwrap_or(7200).min(MAX_TIMEOUT_SECONDS);
        // ShouldBeUnique per integration, for as long as a sync may run: a sync already under
        // way covers this one
        let key = format!("media-server-sync:{}", self.options.integration_id);
        let Some(lock) = RedisLock::acquire(key, timeout).await? else {
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = laravel::task::timeout(
            Duration::from_secs(timeout),
            server_sync::sync(&self.options, &timezone),
        )
        .await;
        lock.release().await?;

        let (method, result) = match outcome {
            Ok(Ok(outcome)) => ("handle", json!(outcome)),
            Ok(Err(error)) => ("failed", json!({"message": error.to_string()})),
            // The queue worker's TimeoutExceededException
            Err(_) => (
                "failed",
                json!({"message": "App\\Jobs\\SyncMediaServer has timed out."}),
            ),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\MediaServerSynced@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
