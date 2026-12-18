use laravel::queue::{Queueable, job};

use crate::playlist::channel_scrubber::{self, Options, Started};
use crate::support::app_time;

/// `ProcessChannelScrubber`: the run started (the scrubber marked processing, its log and the
/// start notification), then its checks queued. Quick, so a sync's chain moves on while the
/// checks run.
#[derive(Queueable)]
pub struct ProcessChannelScrubber {
    pub channel_scrubber_id: i64,
}

#[job(name = "channel-scrubber.run", tries = 1, timeout = 2.hours())]
impl ProcessChannelScrubber {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(None);
        if let Some((options, started)) = channel_scrubber::start(self.channel_scrubber_id, &timezone).await? {
            ScrubChannels {
                options,
                timezone: timezone.iana_name().map(str::to_owned),
                started,
            }
            .dispatch()
            .await?;
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        tracing::error!("Channel scrubber job failed: {error}");
        Ok(())
    }
}

/// A Channel Scrubber run's checks (`ProcessChannelScrubberChunk` for each chunk), then the
/// run's finish (`ProcessChannelScrubberComplete`), or the scrubber failed when the checks did.
#[derive(Queueable)]
pub struct ScrubChannels {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    pub started: Started,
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
                // The completion's own failure is only logged (its `failed()`)
                if let Err(error) = channel_scrubber::finish(&self.started, &counts, &timezone).await {
                    tracing::error!("Channel scrubber complete job failed: {error}");
                }
                Ok(())
            }
            Err(error) => channel_scrubber::fail(self.options.scrubber_id, &error.to_string(), &timezone).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        channel_scrubber::fail(self.options.scrubber_id, &error.to_string(), &timezone).await
    }
}
