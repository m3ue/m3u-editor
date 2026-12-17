use laravel::queue::{Attempt, Queueable, job};

use crate::dvr::post_process;
use crate::dvr::recording::Recording;
use crate::support::settings::GeneralSettings;

/// `StopDvrRecording`: a running recording's proxy broadcast stopped and the recording moved
/// into post-processing, queued (on the worker's `-dvr` queue) by the recordings' "Cancel"
/// action and the scheduler once a recording's end has passed. Unique per recording until it
/// finishes, so back-to-back scheduler ticks queue one stop.
#[derive(Queueable)]
pub struct StopDvrRecording {
    pub recording_id: i64,
}

// The lock lapses past the timeout, so a lost job can't block the recording's next stop for long
#[job(name = "dvr.stop", tries = 1, timeout = 15.seconds(), unique_for = 1.minutes())]
impl StopDvrRecording {
    fn unique_id(&self) -> i64 {
        self.recording_id
    }

    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        if !stop(self.recording_id).await? {
            attempt.fail(laravel::Error::msg(format!(
                "StopDvrRecording: recording {} not found",
                self.recording_id
            )));
        }
        Ok(())
    }
}

/// The recording stopped, or `false` when it no longer exists.
async fn stop(recording_id: i64) -> laravel::Result<bool> {
    let Some(recording) = Recording::find(recording_id).await? else {
        tracing::warn!("StopDvrRecording: recording {recording_id} not found");
        return Ok(false);
    };
    let timezone = GeneralSettings::load().await?.timezone();
    post_process::stop(&recording, &timezone).await?;
    Ok(true)
}

impl StopDvrRecording {
    /// The recording's stop queued, unless one is already waiting.
    pub async fn queue(recording_id: i64) -> laravel::Result<()> {
        Self { recording_id }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .await?;
        Ok(())
    }
}
