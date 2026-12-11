//! The editor's schedule (`routes/console.php`), as its tasks move from PHP's `schedule:run`.
//! The container runs it with `schedule:work`. Overlap locks are kept in Redis, which every
//! process shares.

use laravel::schedule::{self, Schedule};
use laravel::time::ToSpan;

use crate::jobs::EnforceDvrRetention;
use crate::support::settings::GeneralSettings;

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.use_cache("redis");

    // `app:refresh-playlist`: sync the playlists that are due
    schedule
        .call(refresh_playlists)
        .name("app:refresh-playlist")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:refresh-epg`: sync the EPGs that are due
    schedule
        .call(refresh_epgs)
        .name("app:refresh-epg")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:refresh-media-server-integrations`: sync the media server integrations that are due
    schedule
        .call(refresh_media_servers)
        .name("app:refresh-media-server-integrations")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:run-scheduled-backups`: back the database up on the Backups schedule
    schedule
        .call(run_scheduled_backups)
        .name("app:run-scheduled-backups")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:dvr-scheduler-tick`: start due recordings, stop ended ones, resume lost ones
    schedule
        .call(dvr_tick)
        .name("app:dvr-scheduler-tick")
        .every_minute()
        .without_overlapping_for(15.minutes())
        .when(dvr_enabled);

    // `dvr-retention-cleanup`: queued only while DVR is in use, so an hourly no-op job
    // doesn't start the DVR queue supervisor on installs that never use DVR
    schedule
        .call(queue_dvr_retention)
        .name("dvr-retention-cleanup")
        .hourly()
        .without_overlapping_for(15.minutes())
        .when(dvr_enabled)
        .when(dvr_in_use);
}

async fn refresh_playlists() -> laravel::Result<()> {
    let queued = crate::playlist::scheduled_refresh::refresh_due_playlists().await?;
    tracing::debug!(queued, "dispatched playlists for refresh");
    Ok(())
}

async fn refresh_epgs() -> laravel::Result<()> {
    let queued = crate::epg::scheduled_refresh::refresh_due_epgs().await?;
    tracing::debug!(queued, "dispatched EPGs for refresh");
    Ok(())
}

async fn refresh_media_servers() -> laravel::Result<()> {
    let queued = crate::media::scheduled_refresh::refresh_due_integrations().await?;
    tracing::debug!(queued, "dispatched media server integrations for refresh");
    Ok(())
}

async fn run_scheduled_backups() -> laravel::Result<()> {
    if crate::backup::queue_scheduled().await? {
        tracing::info!("queued the scheduled backup");
    }
    Ok(())
}

/// `config('proxy.proxy_integration_enabled') && config('dvr.dvr_enabled')`, which gate the
/// DVR tasks.
async fn dvr_enabled() -> bool {
    crate::xtream::features::proxy_integration_enabled() && crate::xtream::features::dvr_enabled()
}

/// A failed check queues the run anyway, as in PHP.
async fn dvr_in_use() -> bool {
    crate::dvr::retention::dvr_in_use().await.unwrap_or(true)
}

async fn dvr_tick() -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    crate::dvr::tick::tick(laravel::now().timestamp(), &timezone).await;
    Ok(())
}

async fn queue_dvr_retention() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    EnforceDvrRetention {
        options: crate::dvr::retention::Options {
            default_disk: crate::dvr::files::default_disk(),
            disks: crate::dvr::retention::local_disks().await?,
            now: None,
        },
        timezone: Some(settings.timezone_name()),
        context: serde_json::json!([]),
    }
    .dispatch()
    .await?;
    Ok(())
}
