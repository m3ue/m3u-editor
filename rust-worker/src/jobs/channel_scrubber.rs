use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::channel_scrubber::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's `ProcessChannelScrubber` in place of its chunk jobs. The editor's
/// `ChannelsScrubbed` runs `ProcessChannelScrubberComplete` afterwards.
#[derive(Queueable)]
pub struct ScrubChannels {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "channel-scrubber.scan", tries = 1, timeout = 6.hours())]
impl ScrubChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match channel_scrubber::scrub(&self.options, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    scrubber_id = self.options.scrubber_id,
                    dead = counts.dead,
                    live = counts.live,
                    "scrubbed channels"
                );
                report("handle", json!(counts), self.context).await
            }
            Err(error) => report("failed", json!({"message": error.to_string()}), self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report("failed", json!({"message": error.to_string()}), self.context).await
    }
}

async fn report(method: &str, result: Value, context: Value) -> laravel::Result<()> {
    callbacks::push(
        "import",
        &format!("App\\Jobs\\RustWorker\\ChannelsScrubbed@{method}"),
        json!({"result": result, "context": context}),
    )
    .await
}
