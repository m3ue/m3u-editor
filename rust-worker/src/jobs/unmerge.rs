use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::unmerge::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's `UnmergeChannels` and `UnmergeEpisodes` in place of their work. The
/// editor's `Unmerged` sends the job's notification.
#[derive(Queueable)]
pub struct Unmerge {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "unmerge", tries = 1, timeout = 60.minutes())]
impl Unmerge {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let (method, result) = match unmerge::unmerge(&self.options, &timezone).await {
            Ok(reactivated) => ("handle", json!({"reactivated": reactivated})),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\Unmerged@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
