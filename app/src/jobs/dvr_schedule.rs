use laravel::queue::{Attempt, Queueable, job};

use crate::dvr::recorder;
use crate::dvr::recording::Recording;
use crate::dvr::scheduler::{Owners, Scheduler};
use crate::support::settings::GeneralSettings;

/// `StartDvrRecording`: a scheduled recording's capture started on the proxy, or (`resume`)
/// the capture of a running recording the proxy lost restarted. Unique per recording while
/// queued or running, so back-to-back scheduler ticks start it once.
#[derive(Queueable)]
pub struct StartDvrRecording {
    pub recording_id: i64,
    #[serde(default)]
    pub resume: bool,
}

// The lock lapses past the timeout, so a lost job can't hold up the next one for long
#[job(name = "dvr.start", tries = 1, timeout = 30.seconds(), unique_for = 2.minutes())]
impl StartDvrRecording {
    fn unique_id(&self) -> i64 {
        self.recording_id
    }

    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        if !self.start().await? {
            attempt.fail(laravel::Error::msg(format!(
                "StartDvrRecording: recording {} not found",
                self.recording_id
            )));
        }
        Ok(())
    }
}

impl StartDvrRecording {
    /// The recording's start (or resume) queued on the DVR queue, unless one is waiting.
    pub async fn queue(recording_id: i64, resume: bool) -> laravel::Result<()> {
        Self { recording_id, resume }
            .dispatch()
            .on_queue(crate::config::dvr_queue_name())
            .await?;
        Ok(())
    }

    /// The start or resume, or `false` when the recording no longer exists.
    async fn start(&self) -> laravel::Result<bool> {
        let Some(recording) = Recording::find(self.recording_id).await? else {
            tracing::warn!("StartDvrRecording: recording {} not found", self.recording_id);
            return Ok(false);
        };
        let settings = GeneralSettings::load().await?;
        if self.resume {
            // A failed resume leaves the recording as it is (it has footage already); the next
            // tick tries again until the airing ends
            if recording.status == "recording"
                && let Err(error) = recorder::resume(&recording, &settings).await
            {
                tracing::error!(
                    "StartDvrRecording: recording {} failed to resume - {error}",
                    recording.id
                );
            }
            return Ok(true);
        }
        // Cancelled (or otherwise moved on) since it was queued
        if recording.status != "scheduled" {
            tracing::info!(
                recording_id = recording.id,
                "StartDvrRecording: recording {} is no longer Scheduled (status={}) - skipping start",
                recording.id,
                recording.status
            );
            return Ok(true);
        }
        if let Err(error) = recorder::start(&recording, &settings).await {
            recorder::failed_to_start(&recording, &error.to_string(), &settings.timezone()).await?;
        }
        Ok(true)
    }
}

/// `DvrSchedulerTick`: one scheduler tick (start what's due, stop what's ended, resume what the
/// proxy lost). Queued each minute by the editor's scheduler when anything is scheduled or
/// running, and whenever rules change.
#[derive(Queueable)]
pub struct DvrSchedulerTick;

// Unique while queued or running: one tick at a time
#[job(name = "dvr.tick", tries = 1, timeout = 120.seconds(), unique_for = 2.minutes())]
impl DvrSchedulerTick {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = GeneralSettings::load().await?.timezone();
        crate::dvr::tick::tick(laravel::now().timestamp(), &timezone).await;
        Ok(())
    }
}

impl DvrSchedulerTick {
    /// A tick queued on the DVR queue, unless one is already waiting.
    pub async fn queue() -> laravel::Result<()> {
        Self.dispatch().on_queue(crate::config::dvr_queue_name()).await?;
        Ok(())
    }
}

/// `DvrDeepScan`: enabled rules matched against the guide's whole lookahead, so airings more
/// than a tick away get scheduled once an EPG refresh brings them in. Queued after an EPG
/// cache regen for the playlists that use the guide; without owners every rule is scanned.
#[derive(Queueable)]
pub struct DvrDeepScan {
    #[serde(default)]
    pub playlist_ids: Vec<i64>,
    #[serde(default)]
    pub custom_playlist_ids: Vec<i64>,
    #[serde(default)]
    pub merged_playlist_ids: Vec<i64>,
}

#[job(name = "dvr.deep_scan", tries = 1, timeout = 600.seconds(), unique_for = 2.minutes())]
impl DvrDeepScan {
    /// `DvrDeepScan::uniqueId()`: per owner set, so scans for different playlists don't block
    /// each other.
    fn unique_id(&self) -> String {
        let ids = |ids: &[i64]| ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        format!(
            "p:{}|c:{}|m:{}",
            ids(&self.playlist_ids),
            ids(&self.custom_playlist_ids),
            ids(&self.merged_playlist_ids)
        )
    }

    async fn handle(self) -> laravel::Result<()> {
        let owners = Owners {
            playlist_ids: self.playlist_ids,
            custom_playlist_ids: self.custom_playlist_ids,
            merged_playlist_ids: self.merged_playlist_ids,
        };
        scan(&owners).await
    }
}

async fn scan(owners: &Owners) -> laravel::Result<()> {
    let lookahead_days = crate::config::editor().initial_lookahead_days().max(1);
    let scoped = !owners.is_empty();
    tracing::info!(
        lookahead_days,
        scoped,
        playlist_ids = ?owners.playlist_ids,
        custom_playlist_ids = ?owners.custom_playlist_ids,
        merged_playlist_ids = ?owners.merged_playlist_ids,
        "DVR deep scan starting"
    );
    let settings = GeneralSettings::load().await?;
    let scheduler = Scheduler {
        now: laravel::now().timestamp(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    scheduler
        .match_and_schedule(lookahead_days * 1440, scoped.then_some(owners))
        .await?;
    tracing::info!("DVR deep scan complete");
    Ok(())
}
