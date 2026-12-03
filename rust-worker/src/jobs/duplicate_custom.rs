use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::custom_playlist::duplicate::{self as duplicate_custom, Options};
use crate::support::callbacks;

/// Queued by the editor's `DuplicateCustomPlaylist` once it created the copy and its tags. The
/// editor's `CustomPlaylistDuplicated` notifies, or removes the copy when this failed.
#[derive(Queueable)]
pub struct DuplicateCustomPlaylistItems {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.duplicate-items", tries = 1, timeout = 30.minutes())]
impl DuplicateCustomPlaylistItems {
    async fn handle(self) -> laravel::Result<()> {
        let (method, result) = match duplicate_custom::copy(&self.options).await {
            Ok(counts) => ("handle", json!(counts)),
            Err(message) => ("failed", json!({"message": message})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\CustomPlaylistDuplicated@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
