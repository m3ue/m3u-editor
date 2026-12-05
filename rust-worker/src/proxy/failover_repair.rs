//! Playback side effects the editor still runs: `SeriesFailoverLinker::repairEpisode()` and
//! `QueueEpisodePrefetch::dispatchForPlayback()`. Their database gates run here; when one
//! passes, the editor's `EpisodePlaybackRequested` callback runs the method (with its own
//! cooldown), after the redirect where PHP ran it before.

use laravel::db::sqlx::Row as _;
use serde_json::json;

use super::source::StreamEpisode;
use crate::playlist::output::channels::Sql;
use crate::support::callbacks;

async fn exists(sql: Sql) -> bool {
    sql.fetch_all().await.is_ok_and(|rows| !rows.is_empty())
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
    let mut sql = Sql::default();
    sql.push("select 1 from series_failovers where series_id = ")
        .int(series_id)
        .push(" limit 1");
    if !exists(sql).await {
        return;
    }
    let mut sql = Sql::default();
    sql.push("select 1 from episode_failovers where episode_id = ")
        .int(episode.id())
        .push(" limit 1");
    if exists(sql).await {
        return;
    }
    callback("repair_failovers", episode.id()).await;
}

/// `dispatchForPlayback()`'s gates: the playlist prefetches and caching is on.
pub async fn prefetch(
    episode: &StreamEpisode,
    settings: &crate::support::settings::GeneralSettings,
) -> laravel::Result<()> {
    let mut sql = Sql::default();
    sql.push("select cache_prefetch_episodes from playlists where id = ")
        .int(episode.row.playlist_id);
    let rows = sql.fetch_all().await?;
    let count = rows
        .first()
        .and_then(|row| row.try_get::<Option<i16>, _>("cache_prefetch_episodes").ok().flatten())
        .unwrap_or(0);
    if count < 1 || !super::cached::is_enabled(settings) {
        return Ok(());
    }
    callback("prefetch", episode.id()).await;
    Ok(())
}
