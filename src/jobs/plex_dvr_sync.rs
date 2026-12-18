use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;

use crate::media::plex_dvr::{self, Waits};
use crate::proxy::media_server::Integration;

/// `SyncPlexDvrJob`'s debounce: the bursts of channel, playlist and EPG changes that ask for
/// a sync collapse into one, half a minute after the first.
const DEBOUNCE_SECONDS: i64 = 30;

/// The editor's `SyncPlexDvrJob`: each eligible Plex integration's DVR channel map synced to
/// its tuners' HDHR lineups (all of them, or one). Queued through `queue_if_configured()`.
#[derive(Queueable)]
pub struct SyncPlexDvr {
    pub integration_id: Option<i64>,
    /// What asked for the sync, for the logs.
    pub trigger: String,
}

// Unique per integration (or all of them) while queued or running (`SyncPlexDvrJob::uniqueFor()`),
// so the requests during the debounce and the sync collapse into it
#[job(name = "media-server.plex-dvr-sync", tries = 3, timeout = 125.minutes(), unique_for = 2.minutes())]
impl SyncPlexDvr {
    fn unique_id(&self) -> String {
        self.integration_id
            .map_or_else(|| "all".to_owned(), |id| id.to_string())
    }

    async fn handle(self) -> laravel::Result<()> {
        self.sync().await
    }
}

impl SyncPlexDvr {
    /// `dispatchIfConfigured()`: the sync queued after the debounce when a Plex integration
    /// manages a DVR (`integration_id`'s, or any), unless one is already queued or running.
    /// Whether one was asked for.
    pub async fn queue_if_configured(integration_id: Option<i64>, trigger: &str) -> laravel::Result<bool> {
        if eligible(integration_id).first().await?.is_none() {
            tracing::debug!(
                integration_id,
                trigger,
                "SyncPlexDvrJob: skipped dispatch, no eligible Plex DVR integration"
            );
            return Ok(false);
        }
        Self {
            integration_id,
            trigger: trigger.to_owned(),
        }
        .dispatch()
        .delay(DEBOUNCE_SECONDS.seconds())
        .await?;
        Ok(true)
    }

    async fn sync(&self) -> laravel::Result<()> {
        for integration in eligible(self.integration_id).get().await? {
            let outcome = plex_dvr::sync_channels(&integration, Waits::PLEX).await;
            if outcome.success {
                let status = if outcome.changed { "UPDATED" } else { "OK" };
                tracing::info!(
                    integration_id = integration.id,
                    trigger = self.trigger,
                    "SyncPlexDvrJob: [{status}] {}",
                    outcome.message
                );
            } else {
                tracing::warn!(
                    integration_id = integration.id,
                    trigger = self.trigger,
                    "SyncPlexDvrJob: [FAILED] {}",
                    outcome.message
                );
            }
        }
        Ok(())
    }
}

/// `MediaServerIntegration::eligibleForPlexDvr()`: enabled Plex integrations managing a DVR
/// with tuners.
fn eligible(integration_id: Option<i64>) -> laravel::db::Builder<Integration> {
    let query = Integration::query()
        .filter(Integration::kind.eq("plex"))
        .filter(Integration::enabled.eq(true))
        .filter(Integration::plex_management_enabled.eq(true))
        .filter(Integration::plex_dvr_id.is_not_null())
        .filter(Integration::plex_dvr_tuners.is_not_null());
    match integration_id.filter(|id| *id != 0) {
        Some(id) => query.filter(Integration::id.eq(id)),
        None => query,
    }
}
