use laravel::queue::{Queueable, job};

use crate::media::cached_content_dispatch;
use crate::playlist::series_merge;
use crate::support::app_time;

/// `SeriesFailoverLinker::repairEpisode()`, queued by an episode stream once its gates passed
/// (the series has failover series, the episode has none), so pairing never holds up playback.
/// The repair keeps its own cooldown per episode.
#[derive(Queueable)]
pub struct RepairEpisodeFailovers {
    pub episode_id: i64,
}

#[job(name = "episode.repair-failovers", tries = 1, timeout = 5.minutes())]
impl RepairEpisodeFailovers {
    async fn handle(self) -> laravel::Result<()> {
        if let Err(error) = series_merge::repair_episode(self.episode_id, &app_time::timezone(None)).await {
            tracing::warn!(
                episode_id = self.episode_id,
                action = "repair_failovers",
                "Episode playback side effect failed: {error}"
            );
        }
        Ok(())
    }
}

/// The editor's `QueueEpisodePrefetch`: the next episodes after a played one queued into the
/// cache (`prefetchUpcomingEpisodes()`). Queued at most once per episode per throttle window
/// (`dispatchForPlayback()`, in `proxy::failover_repair`).
#[derive(Queueable)]
pub struct QueueEpisodePrefetch {
    pub episode_id: i64,
}

#[job(name = "cache.prefetch-episodes", tries = 1, timeout = 5.minutes())]
impl QueueEpisodePrefetch {
    async fn handle(self) -> laravel::Result<()> {
        cached_content_dispatch::prefetch_upcoming_episodes(self.episode_id, &app_time::timezone(None)).await?;
        Ok(())
    }
}
