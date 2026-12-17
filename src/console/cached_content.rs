//! The cached content commands: `cache:content`, which queues a playlist's movies and episodes
//! for caching, and `cache:cleanup` and `cache:cleanup-orphans`, which the schedule runs daily
//! (at 03:00 and 03:30) and can be run by hand.

use laravel::console::{Console, command};
use laravel::db::col;

use crate::media::{cached_content_dispatch, cached_content_retention};
use crate::models::Playlist;
use crate::proxy::cached;
use crate::support::settings::GeneralSettings;

/// `cache:content`: queue cache downloads for every enabled VOD channel and episode.
#[command("cache:content")]
pub async fn content(
    /// Limit to a single playlist ID.
    #[arg(long)]
    playlist: Option<i64>,
    /// Report what would be queued without queuing anything.
    #[arg(long)]
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    if !cached::is_enabled(&settings) {
        console.warn("Caching is disabled in Settings; nothing queued.");
        return Ok(());
    }
    let timezone = settings.timezone();
    let mut query = Playlist::query().order_by(Playlist::id);
    if let Some(id) = playlist {
        query = query.filter(col("id").eq(id));
    }
    let verb = if dry_run { "would-queue" } else { "queued" };
    let (mut queued, mut skipped) = (0, 0);
    for playlist in query.get().await? {
        let (playlist_queued, playlist_skipped) =
            cached_content_dispatch::cache_playlist(playlist.id, dry_run, &timezone).await?;
        queued += playlist_queued;
        skipped += playlist_skipped;
        console.line(format!(
            "  Playlist {} ({}): {verb}={playlist_queued}, skipped={playlist_skipped}",
            playlist.id, playlist.name,
        ));
    }
    let prefix = if dry_run { "[DRY RUN]" } else { "Done." };
    console.info(format!("{prefix} {verb}={queued}, skipped={skipped}"));
    Ok(())
}

/// `cache:cleanup`: delete cached files whose channel or episode is no longer in its playlist,
/// and release the dynamic group, prefetch and Radarr retention.
#[command("cache:cleanup")]
pub async fn cleanup(
    /// Report what would be deleted without deleting.
    #[arg(long)]
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    if dry_run {
        let count = cached_content_retention::count_cleanup().await?;
        console.info(format!("[DRY RUN] Would delete {count} cached files for cleanup."));
        return Ok(());
    }
    let cleanup = cached_content_retention::cleanup().await?;
    console.info(format!(
        "Released {} dynamic group and {} prefetched file(s).",
        cleanup.released_group_files, cleanup.released_prefetched_files,
    ));
    console.info(format!(
        "Removed {} dynamic-group movies from Radarr.",
        cleanup.removed_movies
    ));
    console.info(format!("Deleted {} cached files for cleanup.", cleanup.deleted));
    Ok(())
}

/// `cache:cleanup-orphans`: delete the cache rows that never got a file, aren't downloading
/// and haven't changed in `--days` days.
#[command("cache:cleanup-orphans")]
pub async fn cleanup_orphans(
    /// Delete orphan rows untouched for this many days.
    #[arg(long, default_value_t = 7)]
    days: i64,
    /// Report what would be deleted without deleting.
    #[arg(long)]
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let days = days.max(1);
    if dry_run {
        let count = cached_content_retention::count_orphans(days).await?;
        console.info(format!(
            "[DRY RUN] Would delete {count} orphan cached_content_files rows older than {days} day(s)."
        ));
        return Ok(());
    }
    let deleted = cached_content_retention::cleanup_orphans(days).await?;
    console.info(format!(
        "Deleted {deleted} orphan cached_content_files rows older than {days} day(s)."
    ));
    Ok(())
}
