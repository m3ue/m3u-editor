use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::media::series_metadata::{self, Options};
use crate::media::series_sync;
use crate::support::app_time;

/// Queued by a series metadata run ([`series_sync`]): the sync pipeline's Series Metadata
/// phase, a playlist's or a user's series fetch, or the fetch actions' named series. Its
/// outcome finishes the run ([`series_sync::fetched`]).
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
        series_sync::fetched(playlist_id, &self.context, result.as_ref().map_err(String::as_str)).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let message = error.to_string();
        series_sync::fetched(self.options.playlist_id, &self.context, Err(&message)).await
    }
}
