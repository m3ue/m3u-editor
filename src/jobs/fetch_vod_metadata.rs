use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::media::vod_metadata::{self, Options};
use crate::media::vod_sync;
use crate::support::app_time;

/// Queued by a VOD metadata run ([`vod_sync`]): the sync pipeline's VOD Metadata phase, a
/// playlist's fetch, or the fetch actions' named channels. Its outcome finishes the run
/// ([`vod_sync::fetched`]).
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
        vod_sync::fetched(playlist_id, &self.context, result.as_ref().map_err(String::as_str)).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        vod_sync::fetched(self.options.playlist_id, &self.context, Err(&error.to_string())).await
    }
}
