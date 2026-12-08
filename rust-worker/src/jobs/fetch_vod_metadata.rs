use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::vod_metadata::{self, Options};
use crate::media::vod_sync;
use crate::support::{app_time, callbacks};

/// Queued for the sync pipeline's VOD Metadata phase ([`vod_sync::start`]), which also finishes
/// it, or by the editor's `ProcessVodChannels` and fetch actions, whose `VodMetadataFetched`
/// records the provider outcomes and runs `ProcessVodChannelsComplete`.
#[derive(Queueable)]
pub struct FetchVodMetadata {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.fetch-vod-metadata", tries = 1, timeout = 180.minutes())]
impl FetchVodMetadata {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let result = async {
            vod_metadata::fetch(&self.options, &timezone)
                .await
                .map_err(|error| error.to_string())
        }
        .await;
        if let Ok(outcome) = &result {
            tracing::info!(
                playlist_id,
                attempted = outcome.attempted,
                failed = outcome.failed,
                "fetched VOD metadata"
            );
        }
        if let Some(run_id) = vod_sync::pipeline_run(&self.context) {
            return vod_sync::fetched(playlist_id, run_id, result.as_ref().map_err(String::as_str)).await;
        }
        let (stage, result) = match result {
            Ok(outcome) => ("completed", json!(outcome)),
            Err(message) => ("failed", json!({"message": message})),
        };
        report(playlist_id, stage, result, &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(run_id) = vod_sync::pipeline_run(&self.context) {
            return vod_sync::fetched(self.options.playlist_id, run_id, Err(&error.to_string())).await;
        }
        report(
            self.options.playlist_id,
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

async fn report(playlist_id: i64, stage: &str, result: Value, context: &Value) -> laravel::Result<()> {
    callbacks::push(
        "import",
        "App\\Jobs\\RustWorker\\VodMetadataFetched@handle",
        json!({"playlist_id": playlist_id, "stage": stage, "result": result, "context": context}),
    )
    .await
}
