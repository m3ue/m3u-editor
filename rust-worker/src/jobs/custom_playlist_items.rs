use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::custom_playlist::items::{self as custom_playlist_items, Options};
use crate::support::callbacks;

/// Queued by the editor's custom playlist add/detach jobs in place of their chunk batch. The
/// editor's `CustomPlaylistItemsProcessed` sends the batch's notification.
#[derive(Queueable)]
pub struct ProcessCustomPlaylistItems {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.items", tries = 1, timeout = 60.minutes())]
impl ProcessCustomPlaylistItems {
    async fn handle(self) -> laravel::Result<()> {
        let counts = custom_playlist_items::run(&self.options).await;
        callbacks::push(
            "import",
            "App\\Jobs\\RustWorker\\CustomPlaylistItemsProcessed@handle",
            json!({"result": counts, "context": self.context}),
        )
        .await
    }
}
