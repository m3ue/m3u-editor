use laravel::queue::{Queueable, job};
use serde::Deserialize;
use serde_json::Value;

use crate::custom_playlist::duplicate::{self, Options};

/// Queued by the editor's `DuplicateCustomPlaylist` once it created the copy and its tags:
/// copies the links, then notifies, or removes the copy when that failed.
#[derive(Queueable)]
pub struct DuplicateCustomPlaylistItems {
    pub options: Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "custom-playlist.duplicate-items", tries = 1, timeout = 30.minutes())]
impl DuplicateCustomPlaylistItems {
    async fn handle(self) -> laravel::Result<()> {
        let copy_name = Copy::deserialize(&self.context)
            .map(|copy| copy.copy_name)
            .unwrap_or_default();
        match duplicate::copy(&self.options).await {
            Ok(_) => duplicate::notify_duplicated(self.options.source_id, &copy_name).await,
            Err(message) => duplicate::fail(self.options.source_id, self.options.copy_id, &message).await,
        }
    }
}

/// The copy's name the editor sends along.
#[derive(Deserialize)]
struct Copy {
    copy_name: String,
}
