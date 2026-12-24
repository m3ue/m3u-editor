//! `app:resolve-pending-aiostreams-candidates`, hourly from the scheduler: a capped batch of
//! AIOStreams movies and episodes that never resolved a stream (failed, or unaired when added
//! and now past their air date) resolved again, oldest attempt first, with one summary
//! notification per owner. Resolved entries are never touched: re-checking a working link is
//! the "poking" some debrid backends ban accounts for.

use std::collections::BTreeMap;

use laravel::db::{self, col};

use crate::jobs::{NotifyAioStreamsResolutionComplete, ResolveAioStreamsChannel, ResolveAioStreamsEpisode};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// `--limit`'s default.
pub const LIMIT: usize = 20;

/// Returns how many channels and episodes it queued.
pub async fn resolve_pending(limit: usize) -> laravel::Result<(usize, usize)> {
    // Every attempt that still finds nothing moves the item's `updated_at`, so titles that keep
    // failing rotate to the back. Movies get half the batch up front so a backlog of them
    // can't starve episodes, then take back whatever episodes don't use.
    let mut channels = pending_channels(limit.div_ceil(2), &[]).await?;
    let episodes = pending_episodes(limit - channels.len()).await?;
    if channels.len() + episodes.len() < limit {
        let taken: Vec<i64> = channels.iter().map(|(id, _)| *id).collect();
        channels.extend(pending_channels(limit - channels.len() - episodes.len(), &taken).await?);
    }

    for (id, _) in &channels {
        ResolveAioStreamsChannel::queue(*id).await?;
    }
    for (id, _) in &episodes {
        ResolveAioStreamsEpisode::queue(*id).await?;
    }

    // `notifyByUser()`: one summary per owner, in the order the owners first appear
    let mut by_user: BTreeMap<i64, (Vec<i64>, Vec<i64>)> = BTreeMap::new();
    let mut order = Vec::new();
    for (id, user_id) in &channels {
        if !by_user.contains_key(user_id) {
            order.push(*user_id);
        }
        by_user.entry(*user_id).or_default().0.push(*id);
    }
    for (id, user_id) in &episodes {
        if !by_user.contains_key(user_id) {
            order.push(*user_id);
        }
        by_user.entry(*user_id).or_default().1.push(*id);
    }
    for user_id in order {
        let (channel_ids, episode_ids) = by_user.remove(&user_id).unwrap_or_default();
        NotifyAioStreamsResolutionComplete {
            channel_ids,
            episode_ids,
            user_id: Some(user_id),
            context: lang::get!("Scheduled resync"),
            attempt: 1,
        }
        .dispatch()
        .delay(laravel::time::ToSpan::seconds(15))
        .await?;
    }
    Ok((channels.len(), episodes.len()))
}

/// `pendingChannels()`: failed AIOStreams movies, as `(id, user_id)`.
async fn pending_channels(limit: usize, except: &[i64]) -> laravel::Result<Vec<(i64, i64)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut filter =
        col("is_custom").eq(true) & col("aio_integration_id").is_not_null() & col("aio_resolution_status").eq("failed");
    if !except.is_empty() {
        filter &= col("id").is_not_in(except.to_vec());
    }
    db::table("channels")
        .select(["id", "user_id"])
        .filter(filter)
        .order_by(col("updated_at").asc())
        .limit(limit as u64)
        .get()
        .await
}

/// `pendingEpisodes()`: failed episodes, and unaired ones whose air date has passed, of series
/// that still belong to an integration (deleting one nulls its series' `aio_integration_id`,
/// and the episode resolve skips those without marking them).
async fn pending_episodes(limit: usize) -> laravel::Result<Vec<(i64, i64)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::column(app_time::instant(), &timezone);
    let integrated = db::table("series")
        .select(["id"])
        .filter(col("series.id").eq(col("episodes.series_id")) & col("aio_integration_id").is_not_null());
    db::table("episodes")
        .select(["id", "user_id"])
        .filter(
            col("is_custom").eq(true)
                & col("aio_item_id").is_not_null()
                & db::exists(integrated)
                & (col("aio_resolution_status").eq("failed")
                    | (col("aio_resolution_status").eq("scheduled") & col("aio_air_date").le(now))),
        )
        .order_by(col("updated_at").asc())
        .limit(limit as u64)
        .get()
        .await
}
