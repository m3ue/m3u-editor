use laravel::db::Values;
use laravel::queue::{Queueable, job};
use serde::Deserialize;
use serde_json::Value;

use crate::epg::mapping::{self, CandidateOptions, MapContext, Options};
use crate::models::EpgMap;
use crate::support::app_time;

/// Queued by the editor's `MapPlaylistChannelsToEpg` in place of its chunk, gather and update
/// jobs, then completes the map (`MapEpgToChannelsComplete`); a run the map's restart stopped
/// reports nothing, as the guarded chain's skipped jobs don't.
#[derive(Queueable)]
pub struct MapEpgChannels {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.map-channels", tries = 1, timeout = 120.minutes())]
impl MapEpgChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match mapping::map(&self.options, &timezone).await {
            Ok(counts) if counts.reset => {
                tracing::info!(
                    map_id = self.options.map_id,
                    "EPG mapping stopped: the map was restarted"
                );
                Ok(())
            }
            Ok(counts) => {
                tracing::info!(
                    map_id = self.options.map_id,
                    mapped = counts.mapped,
                    "mapped EPG channels"
                );
                match MapContext::deserialize(&self.context) {
                    Ok(context) => mapping::complete(&context, counts.mapped, &timezone).await,
                    Err(error) => Err(laravel::Error::msg(format!("EPG mapping without its context: {error}"))),
                }
            }
            Err(error) => fail(&self.context, &error.to_string(), &timezone).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        fail(
            &self.context,
            &error.to_string(),
            &app_time::timezone(self.timezone.as_deref()),
        )
        .await
    }
}

async fn fail(context: &Value, message: &str, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<()> {
    match MapContext::deserialize(context) {
        Ok(context) => mapping::fail(&context, message, timezone).await,
        Err(_) => Ok(()),
    }
}

/// Queued by the editor's `BuildEpgMapCandidatesJob` in place of its build: builds the
/// candidates, then marks the review ready and notifies.
#[derive(Queueable)]
pub struct BuildEpgMapCandidates {
    pub options: CandidateOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.build-map-candidates", tries = 1, timeout = 10.minutes())]
impl BuildEpgMapCandidates {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match mapping::build_candidates(&self.options, &timezone).await {
            Ok(reviewed) => {
                tracing::info!(map_id = self.options.map_id, reviewed, "built EPG map candidates");
                mapping::candidates_built(self.options.map_id, &timezone).await
            }
            Err(error) => {
                tracing::error!(
                    "Rust worker EPG map candidate build failed for map {}: {error}",
                    self.options.map_id
                );
                // The UI stops waiting
                EpgMap::query()
                    .filter(EpgMap::id.eq(self.options.map_id))
                    .update_values(Values::new().set("candidates_building", false))
                    .await?;
                Ok(())
            }
        }
    }
}
