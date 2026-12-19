use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::playlist::unmerge::{self, Options};
use crate::support::app_time;

/// Queued by the editor's `UnmergeChannels` and `UnmergeEpisodes` in place of their work.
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
        match unmerge::unmerge(&self.options, &timezone).await {
            Ok(reactivated) => unmerge::notify(&self.options, reactivated).await,
            Err(error) => {
                tracing::error!("Rust worker {} unmerge run failed: {error}", self.options.kind.as_str());
                Ok(())
            }
        }
    }
}
