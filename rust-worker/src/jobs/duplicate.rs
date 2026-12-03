use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::duplicate::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's `DuplicatePlaylist` in place of its copy. The editor's
/// `PlaylistDuplicated` sends the job's notifications.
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
        let (method, result) = match duplicate::duplicate(&self.options, &timezone).await {
            Ok(copied) => ("handle", json!(copied)),
            Err(message) => ("failed", json!({"message": message})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\PlaylistDuplicated@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
