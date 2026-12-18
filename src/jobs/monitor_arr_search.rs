use laravel::queue::{Queueable, job};

use crate::media::arr::Arr;
use crate::models::ArrIntegration;
use crate::notifications::{Notification, existing_user};
use crate::support::lang;

/// `MonitorArrSearch`: half a minute after a movie goes to Radarr, whether any release its
/// indexers found is approved; the user is warned when none is, so they can pick one by hand.
#[derive(Queueable)]
pub struct MonitorArrSearch {
    pub integration_id: i64,
    pub content_id: i64,
    pub content_title: String,
    pub user_id: i64,
}

#[job(name = "arr.monitor-search", tries = 3, backoff = [10.seconds()], timeout = 2.minutes())]
impl MonitorArrSearch {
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
        if !integration.is_radarr() {
            return Ok(());
        }
        let releases = Arr::make(&integration)?.fetch_releases(self.content_id).await?;
        if releases
            .iter()
            .all(|release| release["approved"] != serde_json::json!(true))
        {
            Notification::warning()
                .title(lang::get("No Approved Releases"))
                .body(lang::trans(
                    "All releases found for \":title\" are rejected by your quality profile or indexer settings. Try adjusting your settings in Radarr, or use Interactive Search to pick a release manually.",
                    &[("title", &self.content_title)],
                ))
                .send_to(user_id)
                .await?;
        }
        Ok(())
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        let Some(user_id) = existing_user(Some(self.user_id)).await? else {
            return Ok(());
        };
        Notification::warning()
            .title(lang::get("Search Check Failed"))
            .body(lang::trans(
                "Could not verify release availability for \":title\". Check Radarr directly.",
                &[("title", &self.content_title)],
            ))
            .send_to(user_id)
            .await
    }
}
