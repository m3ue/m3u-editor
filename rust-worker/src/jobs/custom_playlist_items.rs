use laravel::queue::{Queueable, job};
use serde::Deserialize;
use serde_json::Value;

use crate::custom_playlist::items::{self, Notice, Options};

/// Queued by the editor's custom playlist add/detach jobs in place of their chunk batch, and
/// the batch's notification.
#[derive(Queueable)]
pub struct ProcessCustomPlaylistItems {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.items", tries = 1, timeout = 60.minutes())]
impl ProcessCustomPlaylistItems {
    async fn handle(self) -> laravel::Result<()> {
        let counts = items::run(&self.options).await;
        match Notice::deserialize(&self.context) {
            Ok(notice) => items::finish(&notice, &counts).await,
            Err(error) => {
                tracing::warn!("Custom playlist batch without its notification: {error}");
                Ok(())
            }
        }
    }
}
