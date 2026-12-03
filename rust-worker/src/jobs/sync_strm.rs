use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist_import::sql;
use crate::strm_sync::{self, SeriesOptions, VodOptions};
use crate::{php_queue, php_time};

/// Queued by the editor's sync pipeline for its VOD STRM phases, in place of
/// `SyncVodStrmFiles`' batch chain and cleanup job. The editor's `StrmFilesSynced` refreshes
/// media servers, notifies and completes the phase.
#[derive(Queueable)]
pub struct SyncVodStrm {
    pub options: VodOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.sync-vod-strm", tries = 1, timeout = 120.minutes())]
impl SyncVodStrm {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = php_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let result = async {
            let pool = sql::pool().await.map_err(|error| error.to_string())?;
            strm_sync::sync_vod(&pool, &self.options, &timezone)
                .await
                .map_err(|error| error.to_string())
        }
        .await;

        match result {
            Ok(counts) => {
                tracing::info!(
                    playlist_id,
                    total = counts.total,
                    orphans = counts.orphans_removed,
                    "synced VOD STRM files"
                );
                report(playlist_id, "vod", "completed", json!(counts), &self.context).await
            }
            Err(message) => report(playlist_id, "vod", "failed", json!({"message": message}), &self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report(
            self.options.playlist_id,
            "vod",
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

/// Queued by the editor's sync pipeline for its Series STRM phases, in place of
/// `SyncSeriesStrmFiles`' batch chain and cleanup job.
#[derive(Queueable)]
pub struct SyncSeriesStrm {
    pub options: SeriesOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.sync-series-strm", tries = 1, timeout = 120.minutes())]
impl SyncSeriesStrm {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = php_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        let result = async {
            let pool = sql::pool().await.map_err(|error| error.to_string())?;
            strm_sync::sync_series(&pool, &self.options, &timezone)
                .await
                .map_err(|error| error.to_string())
        }
        .await;

        match result {
            Ok(counts) => {
                tracing::info!(
                    playlist_id,
                    total = counts.total,
                    orphans = counts.orphans_removed,
                    "synced series STRM files"
                );
                report(playlist_id, "series", "completed", json!(counts), &self.context).await
            }
            Err(message) => {
                report(
                    playlist_id,
                    "series",
                    "failed",
                    json!({"message": message}),
                    &self.context,
                )
                .await
            }
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report(
            self.options.playlist_id,
            "series",
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

async fn report(playlist_id: i64, kind: &str, stage: &str, result: Value, context: &Value) -> laravel::Result<()> {
    php_queue::push(
        "import",
        "App\\Jobs\\RustWorker\\StrmFilesSynced@handle",
        json!({"playlist_id": playlist_id, "kind": kind, "stage": stage, "result": result, "context": context}),
    )
    .await
}
