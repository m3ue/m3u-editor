//! `UnmergeChannels` and `UnmergeEpisodes`: a playlist's (or group's, or every) failover links
//! removed, 100 master items at a time, optionally re-enabling the failovers the merge
//! disabled, then the completion notification.

use futures_util::TryStreamExt;
use laravel::db::col;
use laravel::model::update;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::models::{Channel, ChannelFailover, Episode, EpisodeFailover, Series, SeriesFailover};
use crate::notifications::Notification;
use crate::support::{app_time, lang};

/// Master items per chunk, as the PHP jobs collect them.
const CHUNK: u64 = 100;

/// What an unmerge removes the failovers of. Any other value is refused before anything
/// changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Channels,
    Episodes,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Channels => "channels",
            Kind::Episodes => "episodes",
        }
    }
}

/// What the editor queued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub kind: Kind,
    pub user_id: i64,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    /// Channels only.
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default)]
    pub reactivate: bool,
}

/// `sendCompletionNotification()` of `UnmergeChannels` (whose text isn't translated) or
/// `UnmergeEpisodes`.
pub async fn notify(options: &Options, reactivated: u64) -> laravel::Result<()> {
    let (title, message) = if options.kind == Kind::Episodes {
        let mut message = lang::get(if options.playlist_id.is_some() {
            "Episodes in the specified playlist have been unmerged successfully."
        } else {
            "All episodes have been unmerged successfully."
        });
        if reactivated > 0 {
            message.push(' ');
            message.push_str(&lang::trans(
                ":count episode(s) were reactivated.",
                &[("count", &reactivated)],
            ));
        }
        (lang::get("Unmerge complete"), message)
    } else {
        let mut message = if options.playlist_id.is_some() {
            "Channels in the specified playlist have been unmerged successfully."
        } else if options.group_id.is_some() {
            "Channels in the specified group have been unmerged successfully."
        } else {
            "All channels have been unmerged successfully."
        }
        .to_string();
        if reactivated > 0 {
            message.push_str(&format!(" {reactivated} channel(s) were reactivated."));
        }
        ("Unmerge complete".to_string(), message)
    };
    Notification::success()
        .title(title)
        .body(message)
        .send_to(options.user_id)
        .await
}

/// How many failovers were re-enabled, for the notification.
pub async fn unmerge(options: &Options, timezone: &TimeZone) -> laravel::Result<u64> {
    if options.kind == Kind::Episodes {
        episodes(options, timezone).await
    } else {
        channels(options, timezone).await
    }
}

async fn channels(options: &Options, timezone: &TimeZone) -> laravel::Result<u64> {
    let scope = match (options.playlist_id, options.group_id) {
        (Some(playlist_id), _) => Some(Channel::playlist_id.eq(playlist_id)),
        (None, Some(group_id)) => Some(Channel::group_id.eq(group_id)),
        (None, None) => None,
    };
    let Some(scope) = scope else {
        // Every failover of the user
        let mut reactivated = 0;
        if options.reactivate {
            let failovers = ChannelFailover::query()
                .filter(ChannelFailover::user_id.eq(options.user_id))
                .pluck(ChannelFailover::channel_failover_id)
                .await?;
            reactivated = enable_channels(failovers, timezone).await?;
        }
        ChannelFailover::query()
            .filter(ChannelFailover::user_id.eq(options.user_id))
            .delete()
            .await?;
        return Ok(reactivated);
    };

    // Each master's links (the model's scope leaves failover clones out), 100 at a time
    let mut reactivated = 0;
    let mut pages = Channel::query()
        .filter(scope & Channel::is_aio_failover_clone.eq(false))
        .chunk_by_id(CHUNK);
    while let Some(page) = pages.try_next().await? {
        let ids: Vec<i64> = page.iter().map(|channel| channel.id).collect();
        if options.reactivate {
            let failovers = ChannelFailover::query()
                .filter(ChannelFailover::channel_id.is_in(ids.iter().copied()))
                .pluck(ChannelFailover::channel_failover_id)
                .await?;
            reactivated += enable_channels(failovers, timezone).await?;
        }
        ChannelFailover::query()
            .filter(ChannelFailover::channel_id.is_in(ids))
            .delete()
            .await?;
    }
    Ok(reactivated)
}

/// `Channel::whereIn('id', $ids)->where('enabled', false)->update(['enabled' => true])`.
async fn enable_channels(ids: Vec<i64>, timezone: &TimeZone) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    update!(Channel::query().filter(
        Channel::id.is_in(ids) & Channel::enabled.eq(false) & Channel::is_aio_failover_clone.eq(false)
    ) {
        enabled: Some(true),
        updated_at: Some(app_time::now(timezone)),
    })
    .await
}

async fn episodes(options: &Options, timezone: &TimeZone) -> laravel::Result<u64> {
    let Some(playlist_id) = options.playlist_id else {
        let mut reactivated = 0;
        if options.reactivate {
            let failovers = EpisodeFailover::query()
                .filter(EpisodeFailover::user_id.eq(options.user_id))
                .pluck(EpisodeFailover::episode_failover_id)
                .await?;
            reactivated = enable_episodes(failovers, timezone).await?;
        }
        EpisodeFailover::query()
            .filter(EpisodeFailover::user_id.eq(options.user_id))
            .delete()
            .await?;
        SeriesFailover::query()
            .filter(SeriesFailover::user_id.eq(options.user_id))
            .delete()
            .await?;
        return Ok(reactivated);
    };

    let mut reactivated = 0;
    let mut pages = Episode::query()
        .filter(
            Episode::playlist_id.eq(playlist_id)
                & Episode::user_id.eq(options.user_id)
                & col("is_aio_failover_clone").eq(false),
        )
        .chunk_by_id(CHUNK);
    while let Some(page) = pages.try_next().await? {
        let ids: Vec<i64> = page.iter().map(|episode| episode.id).collect();
        if options.reactivate {
            let failovers = EpisodeFailover::query()
                .filter(EpisodeFailover::episode_id.is_in(ids.iter().copied()))
                .pluck(EpisodeFailover::episode_failover_id)
                .await?;
            reactivated += enable_episodes(failovers, timezone).await?;
        }
        EpisodeFailover::query()
            .filter(EpisodeFailover::episode_id.is_in(ids))
            .delete()
            .await?;
    }

    // The playlist's series links
    let series_ids = Series::query()
        .filter(Series::playlist_id.eq(playlist_id) & Series::user_id.eq(options.user_id))
        .pluck(Series::id)
        .await?;
    if !series_ids.is_empty() {
        SeriesFailover::query()
            .filter(SeriesFailover::series_id.is_in(series_ids))
            .delete()
            .await?;
    }
    Ok(reactivated)
}

/// `Episode::whereIn('id', $ids)->where('enabled', false)->update(['enabled' => true])`.
async fn enable_episodes(ids: Vec<i64>, timezone: &TimeZone) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    Episode::query()
        .filter(Episode::id.is_in(ids) & Episode::enabled.eq(false) & col("is_aio_failover_clone").eq(false))
        .update_values(
            laravel::db::Values::new()
                .set("enabled", true)
                .set("updated_at", app_time::now(timezone)),
        )
        .await
}
