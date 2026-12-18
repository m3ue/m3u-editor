use laravel::queue::{Queueable, job};

use crate::custom_playlist::duplicate::{self, Options};

/// `DuplicateCustomPlaylist`: the custom playlist copied with its tags, bouquets and links,
/// then the notifications.
#[derive(Queueable)]
pub struct DuplicateCustomPlaylist {
    pub options: Options,
}

#[job(name = "custom-playlist.duplicate", tries = 1, timeout = 30.minutes())]
impl DuplicateCustomPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        duplicate::run(&self.options).await
    }
}
