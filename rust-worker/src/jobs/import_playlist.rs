use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::php_queue;
use crate::playlist_import::chunks::{self, Finished};
use crate::playlist_import::xtream::{self, Failure};
use crate::playlist_import::{m3u, series};

/// Queued by the editor's `ProcessM3uImport` for an Xtream API playlist (when
/// `RUST_WORKER_ENABLED=true`): fetches the provider's streams, syncs source groups,
/// groups and series categories, and stages the channel rows. The editor's
/// `PlaylistImportStaged` then runs the PHP-side steps and queues `playlist.import-chunks`.
#[derive(Queueable)]
pub struct ImportXtreamPlaylist {
    pub options: xtream::Options,
    /// Opaque state the editor needs back (sync run, timings, backup and reset settings).
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.import-xtream", tries = 1, timeout = 60.minutes())]
impl ImportXtreamPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        let (result, deferred) = xtream::stage(&self.options).await;

        let (job, result) = match result {
            Ok(outcome) => {
                tracing::info!(
                    playlist_id = self.options.playlist_id,
                    "staged Xtream playlist import in {:.2?}",
                    started.elapsed()
                );
                ("App\\Jobs\\RustWorker\\PlaylistImportStaged@handle", json!(outcome))
            }
            Err(failure) => {
                tracing::warn!(
                    playlist_id = self.options.playlist_id,
                    "Xtream playlist import failed: {failure:?}"
                );
                ("App\\Jobs\\RustWorker\\PlaylistImportFailed@handle", json!(failure))
            }
        };

        php_queue::push(
            "import",
            job,
            xtream::callback_data(&self.options, &deferred, result, &self.context),
        )
        .await
    }

    /// A panic or timeout: report it like the PHP job's exception handler would.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let failure = Failure::Exception {
            message: error.to_string(),
        };
        php_queue::push(
            "import",
            "App\\Jobs\\RustWorker\\PlaylistImportFailed@handle",
            xtream::callback_data(
                &self.options,
                &xtream::Deferred::default(),
                json!(failure),
                &self.context,
            ),
        )
        .await
    }
}

/// Queued by the editor's `ProcessM3uImport` for an M3U playlist (when
/// `RUST_WORKER_ENABLED=true`): downloads or opens the file, parses it like
/// `sparkison/m3u-parser`, syncs the groups and stages the rows. The editor's
/// `PlaylistImportStaged` then queues `playlist.import-chunks`.
#[derive(Queueable)]
pub struct ImportM3uPlaylist {
    pub options: m3u::Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.import-m3u", tries = 1, timeout = 60.minutes())]
impl ImportM3uPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        let (job, result) = match m3u::stage(&self.options).await {
            Ok(outcome) => {
                tracing::info!(
                    playlist_id = self.options.playlist_id,
                    "staged M3U playlist import in {:.2?}",
                    started.elapsed()
                );
                ("App\\Jobs\\RustWorker\\PlaylistImportStaged@handle", json!(outcome))
            }
            Err(failure) => {
                tracing::warn!(
                    playlist_id = self.options.playlist_id,
                    "M3U playlist import failed: {failure:?}"
                );
                ("App\\Jobs\\RustWorker\\PlaylistImportFailed@handle", json!(failure))
            }
        };

        php_queue::push("import", job, self.callback_data(result)).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let failure = m3u::M3uFailure::M3uException {
            message: error.to_string(),
        };
        php_queue::push(
            "import",
            "App\\Jobs\\RustWorker\\PlaylistImportFailed@handle",
            self.callback_data(json!(failure)),
        )
        .await
    }
}

impl ImportM3uPlaylist {
    fn callback_data(&self, result: Value) -> Value {
        json!({
            "playlist_id": self.options.playlist_id,
            "batch_no": self.options.batch_no,
            "deferred": {},
            "result": result,
            "context": self.context,
        })
    }
}

/// Queued by the editor once the staging's PHP steps (and any pre-sync backup) are done:
/// upserts the staged channel rows like `ProcessM3uImportChunk`/`ProcessM3uVodImportChunk`.
/// The editor's `PlaylistChannelsImported` then queues the series and completion jobs.
#[derive(Queueable)]
pub struct ImportPlaylistChunks {
    pub options: chunks::Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.import-chunks", tries = 1, timeout = 60.minutes())]
impl ImportPlaylistChunks {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        match chunks::import(&self.options).await? {
            Finished::Reset => Ok(()),
            Finished::Imported { channels } => {
                tracing::info!(
                    playlist_id = self.options.playlist_id,
                    channels,
                    "imported playlist channels in {:.2?}",
                    started.elapsed()
                );
                php_queue::push(
                    "import",
                    "App\\Jobs\\RustWorker\\PlaylistChannelsImported@handle",
                    json!({
                        "playlist_id": self.options.playlist_id,
                        "batch_no": self.options.batch_no,
                        "context": self.context,
                    }),
                )
                .await
            }
        }
    }

    /// Stands in for the PHP import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let _ = std::fs::remove_file(&self.options.stage_file);
        php_queue::push(
            "import",
            "App\\Jobs\\RustWorker\\PlaylistImportFailed@handle",
            json!({
                "playlist_id": self.options.playlist_id,
                "batch_no": self.options.batch_no,
                "result": {"kind": "chain", "message": error.to_string()},
                "context": self.context,
            }),
        )
        .await
    }
}

/// Queued by the editor's `PlaylistChannelsImported` in place of the import chain's
/// `ProcessM3uImportSeriesChunk` jobs: imports every series category in turn. The editor's
/// `PlaylistSeriesImported` then queues the completion job.
#[derive(Queueable)]
pub struct ImportPlaylistSeries {
    pub options: series::Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.import-series", tries = 1, timeout = 180.minutes())]
impl ImportPlaylistSeries {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        let (job, result) = match series::import(&self.options).await {
            Ok(series::Finished::Reset) => return Ok(()),
            Ok(series::Finished::Imported { inserted, updated }) => {
                tracing::info!(
                    playlist_id = self.options.playlist_id,
                    categories = self.options.categories.len(),
                    inserted,
                    updated,
                    "imported playlist series in {:.2?}",
                    started.elapsed()
                );
                ("App\\Jobs\\RustWorker\\PlaylistSeriesImported@handle", Value::Null)
            }
            Err(series::Failed(message)) => {
                tracing::warn!(
                    playlist_id = self.options.playlist_id,
                    "series import failed: {message}"
                );
                (
                    "App\\Jobs\\RustWorker\\PlaylistImportFailed@handle",
                    json!({"kind": "chain", "message": message}),
                )
            }
        };

        php_queue::push(
            "import",
            job,
            json!({
                "playlist_id": self.options.playlist_id,
                "batch_no": self.options.batch_no,
                "result": result,
                "context": self.context,
            }),
        )
        .await
    }

    /// Stands in for the PHP import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        php_queue::push(
            "import",
            "App\\Jobs\\RustWorker\\PlaylistImportFailed@handle",
            json!({
                "playlist_id": self.options.playlist_id,
                "batch_no": self.options.batch_no,
                "result": {"kind": "chain", "message": error.to_string()},
                "context": self.context,
            }),
        )
        .await
    }
}
