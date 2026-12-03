use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::server_sync::{self as media_server_sync, Options};
use crate::support::lock::RedisLock;
use crate::support::{app_time, callbacks};

/// Queued by the editor's `SyncMediaServer` (Emby and Jellyfin) once it tested the connection
/// and checked the libraries. The editor's `MediaServerSynced` finishes the sync.
#[derive(Queueable)]
pub struct SyncMediaServer {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "media-server.sync", tries = 1, timeout = 120.minutes())]
impl SyncMediaServer {
    async fn handle(self) -> laravel::Result<()> {
        // ShouldBeUnique per integration: a sync already under way covers this one
        let key = format!("media-server-sync:{}", self.options.integration_id);
        let Some(lock) = RedisLock::acquire(key, 2 * 60 * 60).await? else {
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = media_server_sync::sync(&self.options, &timezone).await;
        lock.release().await?;

        let (method, result) = match outcome {
            Ok(outcome) => ("handle", json!(outcome)),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\MediaServerSynced@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
