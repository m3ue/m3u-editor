use laravel::queue::{Queueable, job};

use crate::playlist::follow_ups::{self, FollowUp};

/// Queued by the editor in place of its `Bus::chain()`s of `FetchTmdbIds`,
/// `RunPlaylistFindReplaceRules`, `SyncVodStrmFiles`, `SyncSeriesStrmFiles` and
/// `MatchMediaServerSources`: the steps run in order ([`follow_ups::run`]).
#[derive(Queueable)]
pub struct RunFollowUps {
    pub steps: Vec<FollowUp>,
}

#[job(name = "follow-ups", tries = 1, timeout = 15.minutes())]
impl RunFollowUps {
    async fn handle(self) -> laravel::Result<()> {
        follow_ups::run(self.steps).await
    }
}
