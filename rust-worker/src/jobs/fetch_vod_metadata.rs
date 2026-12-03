use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist_import::sql;
use crate::vod_metadata::{self, Options};
use crate::{php_queue, php_time};

/// Queued by the editor's `ProcessVodChannels` (the sync pipeline's VOD Metadata phase) in place
/// of its batch of `ProcessVodChannelsChunk` jobs. The editor's `VodMetadataFetched` records the
/// provider outcomes and runs `ProcessVodChannelsComplete`.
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
        let timezone = php_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let result = async {
            let pool = sql::pool().await.map_err(|error| error.to_string())?;
            vod_metadata::fetch(&pool, &self.options, &timezone)
                .await
                .map_err(|error| error.to_string())
        }
        .await;
        let (stage, result) = match result {
            Ok(outcome) => {
                tracing::info!(
                    playlist_id,
                    attempted = outcome.attempted,
                    failed = outcome.failed,
                    "fetched VOD metadata"
                );
                ("completed", json!(outcome))
            }
            Err(message) => ("failed", json!({"message": message})),
        };
        report(playlist_id, stage, result, &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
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
    php_queue::push(
        "import",
        "App\\Jobs\\RustWorker\\VodMetadataFetched@handle",
        json!({"playlist_id": playlist_id, "stage": stage, "result": result, "context": context}),
    )
    .await
}
