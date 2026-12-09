use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;

use crate::dvr::hls::ManifestPolling;
use crate::dvr::post_process::{self, Handled};
/// `PostProcessDvrRecording`: a finished capture joined, filed and completed, queued (on the
/// worker's `-dvr` queue) by the proxy's DVR callback, a stopped or cancelled recording, and
/// the "Retry" action.
#[derive(Queueable)]
pub struct PostProcessDvrRecording {
    pub recording_id: i64,
}

#[job(name = "dvr.post_process", tries = 2, timeout = 60.minutes())]
impl PostProcessDvrRecording {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // One run per recording at a time (`WithoutOverlapping`, `dontRelease()`): two runs
        // would write the same file and temp directory, so a duplicate that arrives while one
        // runs is dropped (that run does the work).
        let Some(lock) = post_process::lock(self.recording_id).await? else {
            tracing::info!(
                recording_id = self.recording_id,
                "PostProcessDvrRecording: already running for this recording - skipping"
            );
            return Ok(());
        };
        let handled = post_process::handle(self.recording_id, ManifestPolling::PROXY).await;
        lock.release().await?;
        if handled? == Handled::Missing {
            attempt.fail(laravel::Error::msg(format!(
                "PostProcessDvrRecording: recording {} not found",
                self.recording_id
            )));
        }
        Ok(())
    }
}

impl PostProcessDvrRecording {
    /// The recording's post-processing queued after `delay_seconds`.
    pub async fn queue(recording_id: i64, delay_seconds: i64) -> laravel::Result<()> {
        Self { recording_id }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .delay(delay_seconds.seconds())
            .await?;
        Ok(())
    }
}
