use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::custom_playlist::processing::{self, Options};

/// Queued by the editor's `RunCustomPlaylistProcessing` in place of its rules: runs them, then
/// clears the playlist's EPG cache files and notifies.
#[derive(Queueable)]
pub struct RunCustomPlaylistProcessing {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.processing", tries = 1, timeout = 15.minutes())]
impl RunCustomPlaylistProcessing {
    async fn handle(self) -> laravel::Result<()> {
        let outcome = processing::run(&self.options).await;
        processing::finish(&self.options, &outcome).await
    }
}
