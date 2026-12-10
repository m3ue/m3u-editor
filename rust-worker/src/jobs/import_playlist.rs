use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::import::chunks::{self, Finished};
use crate::playlist::import::editor::{self, Context, Failure, Staged};
use crate::playlist::import::{complete, m3u, series, xtream};
use crate::playlist::sync_reset;

/// `ProcessM3uImport`: queued by a sync (`force` skips the processing and auto-sync guards):
/// the playlist marked processing, then its Xtream or M3U staging queued.
#[derive(Queueable)]
pub struct ProcessPlaylistImport {
    pub playlist_id: i64,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub is_new: bool,
    #[serde(default)]
    pub sync_run_id: Option<i64>,
    /// When the import was queued (`microtime(true)`), for the reset guard.
    pub queued_at: f64,
}

#[job(name = "playlist.import", tries = 1, timeout = 60.minutes())]
impl ProcessPlaylistImport {
    async fn handle(self) -> laravel::Result<()> {
        editor::start(&editor::Start {
            playlist_id: self.playlist_id,
            force: self.force,
            is_new: self.is_new,
            sync_run_id: self.sync_run_id,
            queued_at: self.queued_at,
        })
        .await
    }

    /// `failed()`: the import-failed alert.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        editor::send_import_failed_alert(self.playlist_id, &error.to_string()).await;
        Ok(())
    }
}

/// `PlaylistImportFailed`: queued by the editor when a step it still runs (the pre-sync
/// backup) fails.
#[derive(Queueable)]
pub struct FailPlaylistImport {
    pub playlist_id: i64,
    pub batch_no: String,
    pub failure: Failure,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-failed", tries = 1)]
impl FailPlaylistImport {
    async fn handle(self) -> laravel::Result<()> {
        editor::failed(
            self.playlist_id,
            &self.batch_no,
            &Value::Null,
            self.failure,
            &self.context,
        )
        .await
    }
}

/// Queued by `playlist.import` for an Xtream API playlist: fetches the provider's streams,
/// syncs source groups, groups and series categories, and stages the channel rows, then
/// hands them to `playlist.import-chunks` ([`editor::staged`]).
#[derive(Queueable)]
pub struct ImportXtreamPlaylist {
    pub options: xtream::Options,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-xtream", tries = 1, timeout = 60.minutes())]
impl ImportXtreamPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        let (result, deferred) = xtream::stage(&self.options).await;
        let deferred = json!(deferred);
        let (playlist_id, batch_no) = (self.options.playlist_id, self.options.batch_no.as_str());

        match result {
            Ok(outcome) => {
                tracing::info!(
                    playlist_id,
                    "staged Xtream playlist import in {:.2?}",
                    started.elapsed()
                );
                editor::staged(playlist_id, batch_no, &deferred, Staged::Xtream(outcome), self.context).await
            }
            Err(failure) => {
                tracing::warn!(playlist_id, "Xtream playlist import failed: {failure:?}");
                editor::failed(playlist_id, batch_no, &deferred, failure.into(), &self.context).await
            }
        }
    }

    /// A panic or timeout: report it like the PHP job's exception handler would.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let failure = Failure::Exception {
            message: error.to_string(),
        };
        editor::failed(
            self.options.playlist_id,
            &self.options.batch_no,
            &Value::Null,
            failure,
            &self.context,
        )
        .await
    }
}

/// Queued by `playlist.import` for an M3U playlist: downloads or opens the file, parses it
/// like `sparkison/m3u-parser`, syncs the groups and stages the rows, then hands them to
/// `playlist.import-chunks` ([`editor::staged`]).
#[derive(Queueable)]
pub struct ImportM3uPlaylist {
    pub options: m3u::Options,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-m3u", tries = 1, timeout = 60.minutes())]
impl ImportM3uPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        let (playlist_id, batch_no) = (self.options.playlist_id, self.options.batch_no.as_str());
        match m3u::stage(&self.options).await {
            Ok(outcome) => {
                tracing::info!(playlist_id, "staged M3U playlist import in {:.2?}", started.elapsed());
                editor::staged(playlist_id, batch_no, &Value::Null, Staged::M3u(outcome), self.context).await
            }
            Err(failure) => {
                tracing::warn!(playlist_id, "M3U playlist import failed: {failure:?}");
                editor::failed(playlist_id, batch_no, &Value::Null, failure.into(), &self.context).await
            }
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let failure = Failure::M3uException {
            message: error.to_string(),
        };
        editor::failed(
            self.options.playlist_id,
            &self.options.batch_no,
            &Value::Null,
            failure,
            &self.context,
        )
        .await
    }
}

/// Queued once the staging's editor steps (and any pre-sync backup) are done: upserts the
/// staged channel rows like `ProcessM3uImportChunk`/`ProcessM3uVodImportChunk`, then queues
/// the series or completion job ([`editor::channels_imported`]).
#[derive(Queueable)]
pub struct ImportPlaylistChunks {
    pub options: chunks::Options,
    #[serde(default)]
    pub context: Context,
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
                editor::channels_imported(self.options.playlist_id, &self.options.batch_no, self.context).await
            }
        }
    }

    /// Stands in for the PHP import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let _ = std::fs::remove_file(&self.options.stage_file);
        editor::chain_failed(self.options.playlist_id, self.context.sync_run_id, &error.to_string()).await
    }
}

/// Queued by [`editor::channels_imported`] in place of the import chain's
/// `ProcessM3uImportSeriesChunk` jobs: imports every series category in turn, then queues the
/// completion job.
#[derive(Queueable)]
pub struct ImportPlaylistSeries {
    pub options: series::Options,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-series", tries = 1, timeout = 180.minutes())]
impl ImportPlaylistSeries {
    async fn handle(self) -> laravel::Result<()> {
        let started = std::time::Instant::now();
        match series::import(&self.options).await {
            Ok(series::Finished::Reset) => Ok(()),
            Ok(series::Finished::Imported { inserted, updated }) => {
                tracing::info!(
                    playlist_id = self.options.playlist_id,
                    categories = self.options.categories.len(),
                    inserted,
                    updated,
                    "imported playlist series in {:.2?}",
                    started.elapsed()
                );
                editor::series_imported(self.options.playlist_id, &self.options.batch_no, self.context).await
            }
            Err(series::Failed(message)) => {
                tracing::warn!(
                    playlist_id = self.options.playlist_id,
                    "series import failed: {message}"
                );
                editor::chain_failed(self.options.playlist_id, self.context.sync_run_id, &message).await
            }
        }
    }

    /// Stands in for the PHP import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        editor::chain_failed(self.options.playlist_id, self.context.sync_run_id, &error.to_string()).await
    }
}

/// The import chain's `ProcessM3uImportComplete`: the counts, sync invalidation, sync log and
/// cleanup, then the rest ([`editor::completed`]: provider EPG, status, notifications, the
/// SyncPipeline hand-off).
#[derive(Queueable)]
pub struct CompletePlaylistImport {
    pub options: complete::Options,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-complete", tries = 1, timeout = 10.minutes())]
impl CompletePlaylistImport {
    async fn handle(self) -> laravel::Result<()> {
        if let Some(queued_at) = self.options.queued_at
            && sync_reset::was_reset("Playlist", self.options.playlist_id, queued_at).await?
        {
            tracing::info!(
                playlist_id = self.options.playlist_id,
                "skipping playlist import completion: its sync was reset"
            );
            return Ok(());
        }

        let started = std::time::Instant::now();
        let outcome = complete::complete(&self.options).await?;
        tracing::info!(
            playlist_id = self.options.playlist_id,
            "completed playlist import in {:.2?}",
            started.elapsed()
        );

        editor::completed(self.options.playlist_id, outcome, self.context).await
    }

    /// Stands in for the PHP import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        editor::chain_failed(self.options.playlist_id, self.context.sync_run_id, &error.to_string()).await
    }
}
