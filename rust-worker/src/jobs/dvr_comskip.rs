use laravel::queue::{Queueable, job};

/// `ProcessComskipOnRecording`: commercial detection run again on a finished recording,
/// queued (on the worker's `-dvr` queue) by the recordings' "Reprocess Comskip" action and the
/// DVR API.
#[derive(Queueable)]
pub struct ProcessComskipOnRecording {
    pub recording_id: i64,
}

#[job(name = "dvr.comskip", tries = 2, timeout = 10.minutes())]
impl ProcessComskipOnRecording {
    async fn handle(self) -> laravel::Result<()> {
        crate::dvr::comskip::reprocess(self.recording_id).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        crate::dvr::comskip::reprocess_failed(self.recording_id, error).await
    }
}

impl ProcessComskipOnRecording {
    /// The recording's comskip reprocessing queued.
    pub async fn queue(recording_id: i64) -> laravel::Result<()> {
        Self { recording_id }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .await?;
        Ok(())
    }
}
