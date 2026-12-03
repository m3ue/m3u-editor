use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::custom_playlist::processing::{self as custom_playlist_processing, Options};
use crate::support::callbacks;

/// Queued by the editor's `RunCustomPlaylistProcessing` in place of its rules. The editor's
/// `CustomPlaylistProcessed` clears the playlist's EPG cache files and notifies.
#[derive(Queueable)]
pub struct RunCustomPlaylistProcessing {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.processing", tries = 1, timeout = 15.minutes())]
impl RunCustomPlaylistProcessing {
    async fn handle(self) -> laravel::Result<()> {
        let (method, result) = match custom_playlist_processing::run(&self.options).await {
            Ok(counts) => ("handle", json!(counts)),
            Err(message) => ("failed", json!({"message": message})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\CustomPlaylistProcessed@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
