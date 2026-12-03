use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::copy_attributes::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's `CopyAttributesToPlaylist` in place of its writes. The editor's
/// `PlaylistAttributesCopied` moves the custom playlist group tags, clears the target's EPG
/// cache file and notifies.
#[derive(Queueable)]
pub struct CopyAttributesToPlaylist {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.copy-attributes", tries = 1, timeout = 60.minutes())]
impl CopyAttributesToPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let (method, result) = match copy_attributes::run(&self.options, &timezone).await {
            Ok(outcome) => ("handle", json!(outcome)),
            Err(message) => ("failed", json!({"message": message})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\PlaylistAttributesCopied@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
