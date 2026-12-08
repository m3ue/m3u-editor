use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::series_metadata::{self, Options};
use crate::media::{series_sync, vod_sync};
use crate::support::{app_time, callbacks};

/// Queued for the sync pipeline's Series Metadata phase ([`series_sync::start`]), which also
/// completes or fails it, or by the editor's `ProcessM3uImportSeriesEpisodes` and fetch actions,
/// whose `SeriesMetadataFetched` finishes them.
#[derive(Queueable)]
pub struct FetchSeriesMetadata {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.fetch-series-metadata", tries = 1, timeout = 360.minutes())]
impl FetchSeriesMetadata {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let result = async {
            series_metadata::sync(&self.options, &timezone)
                .await
                .map_err(|error| error.to_string())
        }
        .await;
        if let Ok(outcome) = &result {
            tracing::info!(playlist_id, processed = outcome.processed, "fetched series metadata");
        }
        if let Some(run_id) = vod_sync::pipeline_run(&self.context) {
            let outcome = result.as_ref().map_err(String::as_str);
            return series_sync::fetched(playlist_id, run_id, &self.context, outcome).await;
        }
        let (stage, result) = match result {
            Ok(outcome) => ("completed", json!(outcome)),
            Err(message) => ("failed", json!({"message": message})),
        };
        report(playlist_id, stage, result, &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(run_id) = vod_sync::pipeline_run(&self.context) {
            let message = error.to_string();
            return series_sync::fetched(self.options.playlist_id, run_id, &self.context, Err(&message)).await;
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
        "App\\Jobs\\RustWorker\\SeriesMetadataFetched@handle",
        json!({"playlist_id": playlist_id, "stage": stage, "result": result, "context": context}),
    )
    .await
}
