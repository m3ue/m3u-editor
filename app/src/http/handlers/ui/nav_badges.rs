//! The sidebar's count badges: how much is going on behind an entry. Every page shares them as a
//! live prop on the user's `App.Models.User.{id}` channel, and whatever changes a count (a stream
//! starting or ending, a request made or reviewed, a Sonarr or Radarr webhook) pushes the user's
//! new counts there (`refresh`), so the sidebar follows without polling. An entry with nothing
//! going on has no count.
//!
//! The Download Queue's count is what Sonarr and Radarr hold, which only they know (their webhooks
//! can't always reach the editor). A page never waits on them: it shows the count last fetched,
//! and at most once a minute per user it fetches a new one in the background, pushed when it
//! differs, so nothing is fetched while nobody is using the app.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use laravel::broadcast::{Broadcast, Channel};
use laravel::cache;
use laravel::event::Event;
use laravel::inertia::{self, Prop};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::media::arr::Arr;
use crate::models::{ArrIntegration, ArrQueueEvent, MediaRequest, StreamWatchSession, User};

/// The webhook-recorded downloads still underway or waiting on someone, counted while no
/// server's queue could be read.
const ACTIVE_DOWNLOADS: [&str; 2] = ["grabbing", "manual_required"];

/// A user's new counts, which their pages' live `nav_badges` prop takes from the broadcast as
/// they are, without a request back.
#[derive(Event)]
#[event(broadcast(immediately))]
pub struct NavBadgesChanged {
    user_id: i64,
    badges: BTreeMap<String, u64>,
}

impl Broadcast for NavBadgesChanged {
    fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
        Ok(vec![user_channel(self.user_id)?])
    }

    fn broadcast_with(&self) -> laravel::Result<Value> {
        Ok(json!({}))
    }

    fn broadcast_props(&self) -> laravel::Result<Value> {
        Ok(json!({ "nav_badges": self.badges }))
    }
}

fn user_channel(user_id: i64) -> laravel::Result<Channel> {
    Channel::private(format!("App.Models.User.{user_id}"))
}

/// The shared `nav_badges` prop: the user's counts, refreshed by `NavBadgesChanged`. Lazy, so a
/// partial reload of another prop doesn't count them.
pub fn live(user: &User) -> laravel::Result<Prop> {
    let channel = user_channel(user.id)?;
    let user = user.clone();
    Ok(inertia::lazy(async move || for_user(&user).await).live(inertia::on_channel::<NavBadgesChanged>(channel)))
}

/// Push each user's counts to their open pages. A failure is only logged: a badge never fails
/// the change it follows.
pub async fn refresh(user_ids: impl IntoIterator<Item = i64>) {
    let user_ids: BTreeSet<i64> = user_ids.into_iter().filter(|id| *id > 0).collect();
    if let Err(error) = push(user_ids).await {
        tracing::warn!(error = %error, "Failed to broadcast the sidebar's counts");
    }
}

/// `refresh` for the user and every admin, who see everyone's streams.
pub async fn refresh_with_admins(user_id: i64) {
    let admins = User::query().filter(User::is_admin.eq(true)).pluck(User::id).await;
    match admins {
        Ok(admins) => refresh(admins.into_iter().chain([user_id])).await,
        Err(error) => tracing::warn!(error = %error, "Failed to broadcast the sidebar's counts"),
    }
}

async fn push(user_ids: BTreeSet<i64>) -> laravel::Result<()> {
    if user_ids.is_empty() {
        return Ok(());
    }
    let users = User::query().filter(User::id.is_in(user_ids)).get().await?;
    for user in users {
        let badges = for_user(&user).await?;
        NavBadgesChanged {
            user_id: user.id,
            badges,
        }
        .dispatch()
        .await?;
    }
    Ok(())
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

/// `refresh` for one user, boxed: the push counts again, which reaches back to `live_downloads`,
/// and a named future type ends that cycle.
fn refresh_one(user_id: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(refresh([user_id]))
}

/// The items in the user's Sonarr and Radarr queues as last fetched (`None` before the first
/// fetch, or when no server answered), starting a fetch when the last is a minute old.
async fn live_downloads(user_id: i64, integrations: Vec<ArrIntegration>) -> laravel::Result<Option<u64>> {
    let key = format!("nav_badges:downloads:{user_id}");
    let cached = cache::get::<u64>(&key).await?;
    if cache::add(&format!("{key}:fetching"), true, 1.minutes()).await? {
        laravel::task::spawn(async move {
            let count = fetch_queue_counts(&integrations).await;
            let stored = match count {
                Some(count) => cache::put(&key, count, 10.minutes()).await,
                None => cache::forget(&key).await.map(|_| ()),
            };
            if let Err(error) = stored {
                tracing::warn!(error = %error, "Failed to keep the Download Queue's count");
            } else if count != cached {
                refresh_one(user_id).await;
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
