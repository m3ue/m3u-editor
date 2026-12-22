use laravel::queue::{Attempt, Queueable, job};
use laravel::time::{Span, ToSpan};

use crate::backup;
use crate::models::Playlist;
use crate::playlist::import::chunks;
use crate::playlist::import::editor::{self, Context};
use crate::playlist::sync_reset;
use crate::support::php_cache::CacheLock;

use super::ImportPlaylistChunks;

/// `CreateBackup`'s `WithoutOverlapping('create-backup')`: one backup at a time, the others
/// released back for 15 seconds.
const OVERLAP_LOCK: &str = "laravel-queue-overlap:backup.create:create-backup";

/// How long the overlap lock lives without a release (`CreateBackup::$timeout`).
const OVERLAP_SECONDS: u64 = 3600;

/// Runs `create` unless another backup is running, when the attempt is released for 15 seconds.
/// `None` when released.
async fn without_overlapping(attempt: &Attempt, include_files: bool) -> laravel::Result<Option<bool>> {
    let Some(lock) = CacheLock::try_acquire(OVERLAP_LOCK, OVERLAP_SECONDS).await else {
        attempt.release(15.seconds());
        return Ok(None);
    };
    let created = backup::create(include_files).await;
    lock.release().await;
    created.map(Some)
}

/// `CreateBackup::retryUntil()`: how long a backup may wait for its turn, since each release
/// counts as an attempt (`max_errors` bounds real failures). It ends before `reset_stuck`
/// treats the waiting playlist as stuck and queues a fresh import, which the original chain
/// would otherwise run alongside.
fn turn_window() -> Span {
    let stuck = crate::config::editor().stuck_processing_minutes();
    (stuck - 30).max(15).minutes()
}

/// The scheduled backups' limits (`auto_backup_database_max_backups` and
/// `_delete_after_days`), pruned to after the backup.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Prune {
    pub max_backups: i64,
    pub delete_after_days: i64,
}

/// `CreateBackup`, from the Backups page and the backup schedule (which also prunes, as its
/// `PruneOldBackups` chained after did, once a new archive exists).
#[derive(Queueable)]
pub struct CreateBackup {
    #[serde(default)]
    pub include_files: bool,
    #[serde(default)]
    pub prune: Option<Prune>,
}

#[job(name = "backup.create", retry_for = turn_window(), max_errors = 2, timeout = 60.minutes())]
impl CreateBackup {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let started = laravel::now().timestamp();
        if without_overlapping(attempt, self.include_files).await?.is_none() {
            return Ok(());
        }
        if let Some(prune) = self.prune {
            backup::prune(prune.max_backups, prune.delete_after_days, Some(started)).await?;
        }
        Ok(())
    }
}

/// `RestoreBackup`: the archive at `path` on the `local` disk restored over the database.
#[derive(Queueable)]
pub struct RestoreBackup {
    pub path: String,
}

#[job(name = "backup.restore", tries = 1, timeout = 120.minutes())]
impl RestoreBackup {
    async fn handle(self) -> laravel::Result<()> {
        backup::restore::restore(&self.path).await
    }
}

/// `PlaylistBackupRequested`: a playlist set to back up before it syncs gets a database backup
/// once its rows are staged, then its chunks imported. Skipped when the playlist is gone or its
/// sync was reset since.
#[derive(Queueable)]
pub struct BackupBeforePlaylistImport {
    pub playlist_id: i64,
    pub options: chunks::Options,
    #[serde(default)]
    pub context: Context,
}

#[job(name = "playlist.import-backup", retry_for = turn_window(), max_errors = 2, timeout = 60.minutes())]
impl BackupBeforePlaylistImport {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let exists = Playlist::query()
            .filter(Playlist::id.eq(self.playlist_id))
            .first()
            .await?
            .is_some();
        let queued_at = self
            .context
            .queued_at
            .unwrap_or_else(|| laravel::now().timestamp().as_millisecond() as f64 / 1000.0);
        if !exists || sync_reset::was_reset("Playlist", self.playlist_id, queued_at).await? {
            let _ = std::fs::remove_file(&self.options.stage_file);
            return Ok(());
        }
        if without_overlapping(attempt, false).await?.is_none() {
            return Ok(());
        }
        ImportPlaylistChunks {
            options: self.options,
            context: self.context,
        }
        .dispatch()
        .await?;
        Ok(())
    }

    /// The import chain's `->catch()`.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let _ = std::fs::remove_file(&self.options.stage_file);
        editor::chain_failed(self.playlist_id, self.context.sync_run_id, &error.to_string()).await
    }
}
