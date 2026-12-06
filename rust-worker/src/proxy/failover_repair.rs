//! Playback side effects the editor still runs: `SeriesFailoverLinker::repairEpisode()` and
//! `QueueEpisodePrefetch::dispatchForPlayback()`. Their database gates run here; when one
//! passes, the editor's `EpisodePlaybackRequested` callback runs the method (with its own
//! cooldown), after the redirect where PHP ran it before.

use laravel::db::{self, col};
use serde_json::json;

use super::source::StreamEpisode;
use crate::support::callbacks;

/// Whether the table has a row for this id (a failed query reads as none).
async fn has_row(table: &str, column: &str, id: i64) -> bool {
    db::table(table)
        .filter(col(column).eq(id))
        .exists()
        .await
        .unwrap_or(false)
}

async fn callback(action: &str, episode_id: i64) {
    if let Err(error) = callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\EpisodePlaybackRequested@handle",
        json!({ "action": action, "episode_id": episode_id }),
    )
    .await
    {
        tracing::warn!(episode_id, "Failed to queue an episode playback callback: {error}");
    }
}

/// `repairEpisode()`'s gates: the series has failover series and the episode has none.
pub async fn repair_episode(episode: &StreamEpisode) {
    let Some(series_id) = episode.row.series_id.filter(|id| *id != 0) else {
        return;
    };
    if !has_row("series_failovers", "series_id", series_id).await {
        return;
    }
    if has_row("episode_failovers", "episode_id", episode.id()).await {
        return;
    }
    callback("repair_failovers", episode.id()).await;
}

/// `dispatchForPlayback()`'s gates: the playlist prefetches and caching is on.
pub async fn prefetch(
    episode: &StreamEpisode,
    settings: &crate::support::settings::GeneralSettings,
) -> laravel::Result<()> {
    let count = db::table("playlists")
        .filter(col("id").eq(episode.row.playlist_id))
        .value::<i16>("cache_prefetch_episodes")
        .await?
        .unwrap_or(0);
    if count < 1 || !super::cached::is_enabled(settings) {
        return Ok(());
    }
    callback("prefetch", episode.id()).await;
    Ok(())
}
