use laravel::queue::{Attempt, Queueable, job};

use crate::dvr::recording::{Recording, Setting};
use crate::dvr::{enrich, events, library};
use crate::jobs::GenerateDvrNfo;
use crate::support::settings::GeneralSettings;

/// `EnrichDvrMetadata`: a completed recording's TMDB/TVMaze metadata, then its NFOs (when its
/// setting writes them) and its VOD integration. Queued by post-processing and the TV API's
/// "Refresh Artwork".
#[derive(Queueable)]
pub struct EnrichDvrMetadata {
    pub recording_id: i64,
}

#[job(name = "dvr.enrich", tries = 3, backoff = [10.seconds(), 30.seconds(), 60.seconds()], timeout = 60.seconds())]
impl EnrichDvrMetadata {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let Some((recording, setting)) = load(self.recording_id).await? else {
            tracing::warn!("EnrichDvrMetadata: recording {} not found", self.recording_id);
            attempt.fail(laravel::Error::msg(format!(
                "EnrichDvrMetadata: recording {} not found",
                self.recording_id
            )));
            return Ok(());
        };
        let timezone = GeneralSettings::load().await?.timezone();
        tracing::info!(
            recording_id = recording.id,
            title = %recording.title,
            "DVR metadata enrichment starting for recording {}",
            recording.id
        );
        recording.set_step(Some("Enriching metadata"), &timezone).await?;
        enrich::enrich(&recording, setting.as_ref(), &timezone).await?;

        if setting.as_ref().is_some_and(|setting| setting.generate_nfo_files) {
            tracing::info!(
                recording_id = recording.id,
                "DVR metadata enrichment complete for recording {} - dispatching NFO generation",
                recording.id
            );
            GenerateDvrNfo {
                recording_id: recording.id,
            }
            .dispatch()
            .await?;
        }
        tracing::info!(
            recording_id = recording.id,
            "DVR metadata enrichment complete for recording {} - dispatching VOD integration",
            recording.id
        );
        IntegrateDvrRecordingToVod::queue(recording.id).await
    }
}

impl EnrichDvrMetadata {
    /// The recording's enrichment, on the worker's `-dvr` queue.
    pub async fn queue(recording_id: i64) -> laravel::Result<()> {
        Self { recording_id }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .await?;
        Ok(())
    }
}

/// `IntegrateDvrRecordingToVod`: a completed recording filed in the VOD library, then its
/// status broadcast again so TV clients that refreshed on "completed" see the new entry.
#[derive(Queueable)]
pub struct IntegrateDvrRecordingToVod {
    pub recording_id: i64,
}

#[job(name = "dvr.integrate", tries = 3, timeout = 30.seconds())]
impl IntegrateDvrRecordingToVod {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let Some((recording, setting)) = load(self.recording_id).await? else {
            tracing::warn!("IntegrateDvrRecordingToVod: recording {} not found", self.recording_id);
            attempt.fail(laravel::Error::msg(format!(
                "IntegrateDvrRecordingToVod: recording {} not found",
                self.recording_id
            )));
            return Ok(());
        };
        let settings = GeneralSettings::load().await?;
        let timezone = settings.timezone();
        tracing::info!(
            recording_id = recording.id,
            title = %recording.title,
            "DVR VOD integration starting for recording {}",
            recording.id
        );
        recording.set_step(Some("Creating VOD entry"), &timezone).await?;
        library::Integration::new(&settings, &timezone)
            .integrate(&recording, setting.as_ref())
            .await?;
        // The pipeline is done
        recording.set_step(None, &timezone).await?;
        // Post-processing's completion broadcast went out before these rows existed (#1403)
        events::broadcast_status(recording.id, Some(&recording.status), &timezone).await;
        tracing::info!(
            recording_id = recording.id,
            "DVR VOD integration complete for recording {}",
            recording.id
        );
        Ok(())
    }
}

impl IntegrateDvrRecordingToVod {
    /// The recording's VOD integration, on the worker's `-dvr` queue.
    pub async fn queue(recording_id: i64) -> laravel::Result<()> {
        Self { recording_id }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .await?;
        Ok(())
    }
}

/// The recording and its DVR setting (`with('dvrSetting')`).
async fn load(recording_id: i64) -> laravel::Result<Option<(Recording, Option<Setting>)>> {
    let Some(recording) = Recording::query().find(recording_id).await? else {
        return Ok(None);
    };
    let setting = Setting::query().find(recording.dvr_setting_id).await?;
    Ok(Some((recording, setting)))
}
