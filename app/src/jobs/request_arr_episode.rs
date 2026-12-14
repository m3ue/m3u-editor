use laravel::queue::{Queueable, job};

use crate::media::arr::Arr;
use crate::models::ArrIntegration;
use crate::notifications::{Notification, existing_user};
use crate::support::lang;

/// `RequestArrEpisode`: a requested episode monitored and searched once Sonarr has indexed the
/// series it was just given (`SonarrService::requestEpisode()`). Eight tries five seconds
/// apart, as Sonarr usually indexes within a few seconds of the add.
#[derive(Queueable)]
pub struct RequestArrEpisode {
    pub integration_id: i64,
    pub sonarr_series_id: i64,
    pub season_number: i64,
    pub episode_number: i64,
    pub user_id: i64,
    pub show_title: String,
}

#[job(name = "arr.request-episode", tries = 8, backoff = [5.seconds()], timeout = 2.minutes())]
impl RequestArrEpisode {
    async fn handle(self) -> laravel::Result<()> {
        let Some(integration) = ArrIntegration::query()
            .filter(ArrIntegration::id.eq(self.integration_id))
            .first()
            .await?
        else {
            return Ok(());
        };
        let Some(user_id) = existing_user(Some(self.user_id)).await? else {
            return Ok(());
        };
        let arr = Arr::make(&integration)?;
        // Not indexed yet: the error retries after the backoff
        arr.monitor_and_search_episode(self.sonarr_series_id, self.season_number, self.episode_number)
            .await
            .map_err(laravel::Error::msg)?;
        Notification::success()
            .title(lang::get("Episode Queued"))
            .body(self.body("\":show\" S:s E:e has been queued for download."))
            .send_to(user_id)
            .await
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let Some(user_id) = existing_user(Some(self.user_id)).await? else {
            return Ok(());
        };
        Notification::danger()
            .title(lang::get("Episode Request Failed"))
            .body(self.body(
                "Could not queue \":show\" S:s E:e after multiple attempts. Sonarr may still be indexing, try again in a moment.",
            ))
            .send_to(user_id)
            .await
    }
}

impl RequestArrEpisode {
    fn body(&self, key: &str) -> String {
        let season = format!("{:02}", self.season_number);
        let episode = format!("{:02}", self.episode_number);
        lang::trans(key, &[("show", &self.show_title), ("s", &season), ("e", &episode)])
    }
}
