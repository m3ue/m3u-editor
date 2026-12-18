//! Playback side effects of an episode stream: `SeriesFailoverLinker::repairEpisode()` and
//! `QueueEpisodePrefetch::dispatchForPlayback()`. Their cheap database gates run here, and
//! the work is queued, so the stream's redirect never waits on it.

use laravel::db::{self, col};

use super::source::StreamEpisode;
use crate::jobs::{QueueEpisodePrefetch, RepairEpisodeFailovers};
use crate::support::php_cache;

/// `QueueEpisodePrefetch::THROTTLE_SECONDS`: repeat plays (and player Range retries) of the
/// same episode inside this window queue nothing new.
const PREFETCH_THROTTLE_SECONDS: i64 = 600;

/// Whether the table has a row for this id (a failed query reads as none).
async fn has_row(table: &str, column: &str, id: i64) -> bool {
    db::table(table)
        .filter(col(column).eq(id))
        .exists()
        .await
        .unwrap_or(false)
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
    let episode_id = episode.id();
    if let Err(error) = (RepairEpisodeFailovers { episode_id }).dispatch().await {
        tracing::warn!(episode_id, "Failed to queue an episode failover repair: {error}");
    }
}

/// `dispatchForPlayback()`: the prefetch queued when the playlist prefetches and caching is
/// on, at most once per episode per throttle window.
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
    let episode_id = episode.id();
    if !php_cache::add_number(
        &format!("cache-prefetch:episode:{episode_id}"),
        1,
        PREFETCH_THROTTLE_SECONDS,
    )
    .await
    {
        return Ok(());
    }
    QueueEpisodePrefetch { episode_id }.dispatch().await?;
    Ok(())
}
