use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::playlist::duplicate::{self, Options};
use crate::support::app_time;

/// Queued by the editor's `DuplicatePlaylist` in place of its copy, and its notifications.
#[derive(Queueable)]
pub struct DuplicatePlaylist {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.duplicate", tries = 1, timeout = 60.minutes())]
impl DuplicatePlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = duplicate::duplicate(&self.options, &timezone).await;
        duplicate::notify(&self.options, &outcome).await
    }
}
