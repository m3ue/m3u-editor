//! The sidebar's count badges: how much is going on behind an entry, with every page and polled
//! by the sidebar (`/nav-badges`) while it's shown. An entry with nothing going on has no count.
//!
//! The Download Queue's count is what Sonarr and Radarr hold, which only they know (their webhooks
//! can't always reach the editor). A page never waits on them: it shows the count last fetched,
//! and at most once a minute per user it fetches a new one in the background, so nothing is
//! fetched while nobody is using the app.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::cache;
use laravel::prelude::*;

use crate::media::arr::Arr;
use crate::models::{ArrIntegration, ArrQueueEvent, MediaRequest, StreamWatchSession, User};

/// The webhook-recorded downloads still underway or waiting on someone, counted while no
/// server's queue could be read.
const ACTIVE_DOWNLOADS: [&str; 2] = ["grabbing", "manual_required"];

/// The counts the sidebar polls, so they follow what's going on between page visits.
pub(super) async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<BTreeMap<String, u64>>> {
    Ok(Json(for_user(&user).await?))
}

/// Each entry's count, by its sidebar `href`.
pub async fn for_user(user: &User) -> laravel::Result<BTreeMap<String, u64>> {
    let mut badges = BTreeMap::new();
    if user.has_permission("use_integrations") {
        let integrations = crate::media::arr_queue::integrations(user.id).await?;
        if !integrations.is_empty() {
            let ids: Vec<i64> = integrations.iter().map(|integration| integration.id).collect();
            let requests = MediaRequest::query()
                .filter(MediaRequest::arr_integration_id.is_in(ids.clone()) & MediaRequest::status.eq("pending"))
                .count()
                .await?;
            let downloads = match live_downloads(user.id, integrations).await? {
                Some(count) => count,
                None => {
                    ArrQueueEvent::query()
                        .filter(
                            ArrQueueEvent::arr_integration_id.is_in(ids)
                                & ArrQueueEvent::status.is_in(ACTIVE_DOWNLOADS),
                        )
                        .count()
                        .await?
                }
            };
            badges.insert("/download-queue".to_owned(), requests + downloads);
        }
    }
    if user.can_use_proxy() {
        let mut streams = StreamWatchSession::query().filter(StreamWatchSession::ended_at.is_null());
        if !user.is_admin {
            streams = streams.filter(StreamWatchSession::user_id.eq(user.id));
        }
        badges.insert("/m3u-proxy-stream-monitor".to_owned(), streams.count().await?);
    }
    badges.retain(|_, count| *count > 0);
    Ok(badges)
}

/// The items in the user's Sonarr and Radarr queues as last fetched (`None` before the first
/// fetch, or when no server answered), starting a fetch when the last is a minute old.
async fn live_downloads(user_id: i64, integrations: Vec<ArrIntegration>) -> laravel::Result<Option<u64>> {
    let key = format!("nav_badges:downloads:{user_id}");
    let cached = cache::get::<u64>(&key).await?;
    if cache::add(&format!("{key}:fetching"), true, 1.minutes()).await? {
        laravel::task::spawn(async move {
            match fetch_queue_counts(&integrations).await {
                Some(count) => cache::put(&key, count, 10.minutes()).await,
                None => cache::forget(&key).await.map(|_| ()),
            }
        });
    }
    Ok(cached)
}

/// The queues' total, over the servers that answered: `None` when none did.
async fn fetch_queue_counts(integrations: &[ArrIntegration]) -> Option<u64> {
    let mut total = None;
    for integration in integrations {
        let Ok(arr) = Arr::make(integration) else {
            continue;
        };
        if let Ok(Some(count)) = arr.queue_count().await {
            total = Some(total.unwrap_or(0) + count);
        }
    }
    total
}
