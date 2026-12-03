use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::epg::mapping::{self as epg_mapping, CandidateOptions, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's `MapPlaylistChannelsToEpg` in place of its chunk, gather and update
/// jobs. The editor's `EpgChannelsMapped` queues `MapEpgToChannelsComplete` afterwards; a run the
/// map's restart stopped reports nothing, as the guarded chain's skipped jobs don't.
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
        match epg_mapping::map(&self.options, &timezone).await {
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
        &format!("App\\Jobs\\RustWorker\\EpgChannelsMapped@{method}"),
        json!({"result": result, "context": context}),
    )
    .await
}

/// Queued by the editor's `BuildEpgMapCandidatesJob` in place of its build. The editor's
/// `EpgMapCandidatesBuilt` marks the review ready and notifies.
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
        let method = "App\\Jobs\\RustWorker\\EpgMapCandidatesBuilt";
        match epg_mapping::build_candidates(&self.options, &timezone).await {
            Ok(reviewed) => {
                tracing::info!(map_id = self.options.map_id, reviewed, "built EPG map candidates");
                callbacks::push(
                    "default",
                    &format!("{method}@handle"),
                    json!({"result": {"reviewed": reviewed}, "context": self.context}),
                )
                .await
            }
            Err(error) => {
                callbacks::push(
                    "default",
                    &format!("{method}@failed"),
                    json!({"result": {"message": error.to_string()}, "context": self.context}),
                )
                .await
            }
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        callbacks::push(
            "default",
            "App\\Jobs\\RustWorker\\EpgMapCandidatesBuilt@failed",
            json!({"result": {"message": error.to_string()}, "context": self.context}),
        )
        .await
    }
}
