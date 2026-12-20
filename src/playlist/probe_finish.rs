//! The notifications and phase completion around a stream probe pass, as `ProbeChannelStreams`,
//! `ProbeStreams` and their completion jobs (`ProbeChannelStreamsComplete`,
//! `ProbeStreamsComplete`) send them: the started notification, the counts once the pass
//! finished, the failure notification, and the pipeline's probe phase.

use laravel::db::{self, col};
use laravel::time::civil::DateTime;
use serde::Deserialize;
use serde_json::Value;

use crate::jobs::CompleteSyncPhase;
use crate::models::SyncRunPhase;
use crate::notifications::{Notification, existing_user};
use crate::playlist::stream_probe::BreakerSummary;
use crate::support::lang;

/// What the probe's context carries (`SyncPipelineService` or the probe actions set it).
#[derive(Debug, Default, Deserialize)]
pub struct Context {
    #[serde(default)]
    sync_run_id: Option<i64>,
    #[serde(default)]
    channel_ids: Option<Vec<i64>>,
    #[serde(default)]
    episode_ids: Option<Vec<i64>>,
    #[serde(default)]
    notify_user_id: Option<i64>,
}

impl Context {
    pub fn from_value(context: &Value) -> Self {
        serde_json::from_value(context.clone()).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Live,
    Vod,
    Series,
}

impl Kind {
    pub fn from_name(name: &str) -> Self {
        match name {
            "live" => Self::Live,
            "series" => Self::Series,
            _ => Self::Vod,
        }
    }

    fn phase(self) -> SyncRunPhase {
        match self {
            Self::Live => SyncRunPhase::LiveProbe,
            Self::Vod => SyncRunPhase::VodProbe,
            Self::Series => SyncRunPhase::SeriesProbe,
        }
    }
}

/// `ProbeChannelStreams::notifyStarted()` / `ProbeStreams::notifyStarted()` to the playlist's user.
pub async fn started(kind: Kind, playlist_id: i64, total: usize) -> laravel::Result<()> {
    let Some(user_id) = playlist_user(playlist_id).await? else {
        return Ok(());
    };
    let notification = if kind == Kind::Live {
        Notification::info()
            .title(lang::get("Stream probing started"))
            .body(lang::trans(
                "Probing :total channel(s). You will be notified when complete.",
                &[("total", &total)],
            ))
    } else {
        Notification::info()
            .title(lang::get("VOD stream probing started"))
            .body(lang::trans(
                "Probing :total VOD channel(s) and episode(s). You will be notified when complete.",
                &[("total", &total)],
            ))
    };
    notification.send_to(user_id).await
}

/// Nothing was due for probing (`failure` is none), or the pass failed: the failure
/// notification (`notifyUserOfFailure()`), then the phase, as the PHP orchestrators complete
/// it on their early returns so the sync moves on.
pub async fn finish(kind: Kind, playlist_id: i64, failure: Option<&str>, context: &Context) -> laravel::Result<()> {
    if let Some(message) = failure
        && let Some(user_id) = playlist_user(playlist_id).await?
    {
        let title = if kind == Kind::Live {
            "Stream probing failed"
        } else {
            "VOD stream probing failed"
        };
        Notification::danger()
            .title(lang::get(title))
            .body(message)
            .send_to(user_id)
            .await?;
    }
    complete_phase(kind, context).await
}

/// `ProbeChannelStreamsComplete::handle()`: the channels probed since `start`, the user's
/// notification and the Live Probe phase.
pub async fn live_completed(playlist_id: i64, total: usize, start: &str, context: &Context) -> laravel::Result<()> {
    let start = probe_start(start)?;
    // A probe of named channels has no playlist (sent as 0)
    let mut query = db::table("channels").filter(col("stream_stats_probed_at").ge(start));
    if playlist_id != 0 {
        // A playlist's pass probes its live channels only
        query = query
            .filter(col("playlist_id").eq(playlist_id))
            .filter(col("is_vod").eq(false));
    }
    let probed = match context
        .channel_ids
        .as_ref()
        .filter(|ids| !ids.is_empty() && playlist_id == 0)
    {
        // Named channels, a chunk at a time (a Select all can name a whole provider's)
        Some(ids) => {
            let mut probed = 0;
            for chunk in ids.chunks(5000) {
                probed += query.clone().filter(col("id").is_in(chunk)).count().await? as usize;
            }
            probed
        }
        None => query.count().await? as usize,
    };
    let failed = total.saturating_sub(probed);
    tracing::info!("ProbeChannelStreams: Completed. Probed: {probed}, Failed: {failed}, Total: {total}");

    let user_id = if playlist_id != 0 {
        playlist_user(playlist_id).await?
    } else {
        match context.channel_ids.as_ref().and_then(|ids| ids.first()) {
            Some(&channel_id) => {
                let user_id = db::table("channels")
                    .filter(col("id").eq(channel_id))
                    .value::<i64>("user_id")
                    .await?;
                existing_user(user_id).await?
            }
            None => None,
        }
    };
    if let Some(user_id) = user_id {
        Notification::success()
            .title(lang::get("Stream probing completed"))
            .body(live_body(probed, total, failed))
            .send_to(user_id)
            .await?;
    }
    complete_phase(Kind::Live, context).await
}

/// `ProbeStreamsComplete::handle()`: the VOD channels and episodes measured since `start`, the
/// user's notification and the VOD or Series Probe phase.
pub async fn vod_completed(
    kind: Kind,
    playlist_id: i64,
    total: usize,
    start: &str,
    breaker: Option<&BreakerSummary>,
    failure_threshold: i64,
    context: &Context,
) -> laravel::Result<()> {
    let start = probe_start(start)?;
    let mut channels = db::table("channels").filter(col("stream_stats_probed_at").ge(start));
    let mut episodes = db::table("episodes").filter(col("stream_stats_probed_at").ge(start));
    // A probe of named items (the probe actions) has no playlist (sent as 0)
    if playlist_id != 0 {
        channels = channels.filter(col("playlist_id").eq(playlist_id));
        episodes = episodes.filter(col("playlist_id").eq(playlist_id));
    } else {
        channels = channels.filter(col("id").is_in(context.channel_ids.clone().unwrap_or_default()));
        episodes = episodes.filter(col("id").is_in(context.episode_ids.clone().unwrap_or_default()));
    }

    // Failed probes and inferred (copied) series stats also stamp stream_stats_probed_at,
    // so only rows with stats of their own count as probed.
    let probed = channels.filter(col("stream_stats").is_not_null()).count().await?
        + episodes
            .clone()
            .filter(col("stream_stats").is_not_null())
            .filter(col("stream_stats_inferred_from_id").is_null())
            .count()
            .await?;
    let probed = probed as usize;
    let inferred = episodes
        .filter(col("stream_stats_inferred_from_id").is_not_null())
        .count()
        .await? as usize;
    let failed = total.saturating_sub(probed);
    let tripped = breaker.is_some_and(|breaker| breaker.tripped);
    tracing::info!(
        "ProbeStreams: Completed. Probed: {probed}, Failed: {failed}, Inferred: {inferred}, Total: {total}, Paused: {}",
        if tripped { "yes" } else { "no" }
    );

    let user_id = if playlist_id != 0 {
        playlist_user(playlist_id).await?
    } else {
        existing_user(context.notify_user_id).await?
    };
    if let Some(user_id) = user_id {
        let inferred_note = if inferred > 0 {
            format!(
                " {}",
                lang::trans(
                    ":count episode(s) reused stream info from a probed episode of the same season or series.",
                    &[("count", &inferred)],
                )
            )
        } else {
            String::new()
        };
        let notification = match breaker.filter(|breaker| breaker.tripped) {
            Some(breaker) => Notification::warning().title(lang::get("VOD stream probing paused")).body(
                lang::trans(
                    "Stopped after :failed of :attempted probes failed (more than :threshold%). The provider may be unreachable. Streams that were not probed will be tried again on the next sync.",
                    &[
                        ("failed", &breaker.failed),
                        ("attempted", &breaker.attempted),
                        ("threshold", &failure_threshold),
                    ],
                ) + &inferred_note,
            ),
            None => {
                let body = if failed > 0 {
                    lang::trans(
                        "Probed :probed of :total VOD channel(s) and episode(s). (:failed failed)",
                        &[("probed", &probed), ("total", &total), ("failed", &failed)],
                    )
                } else {
                    lang::trans(
                        "Probed :probed of :total VOD channel(s) and episode(s).",
                        &[("probed", &probed), ("total", &total)],
                    )
                };
                Notification::success()
                    .title(lang::get("VOD stream probing completed"))
                    .body(body + &inferred_note)
            }
        };
        notification.send_to(user_id).await?;
    }
    complete_phase(kind, context).await
}

/// `Carbon::parse($start)`: the pass's start in the editor's wall-clock time, bound as the
/// `timestamp without time zone` it is compared with.
fn probe_start(start: &str) -> laravel::Result<DateTime> {
    start
        .parse()
        .map_err(|error| laravel::Error::msg(format!("Invalid probe start {start:?}: {error}")))
}

/// `ProbeChannelStreamsComplete`'s body (not translated there).
fn live_body(probed: usize, total: usize, failed: usize) -> String {
    let mut body = format!("Probed {probed} of {total} channel(s).");
    if failed > 0 {
        body.push_str(&format!(" ({failed} failed)"));
    }
    body
}

/// `Playlist::find($id)?->user`.
async fn playlist_user(playlist_id: i64) -> laravel::Result<Option<i64>> {
    let user_id = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<i64>("user_id")
        .await?;
    existing_user(user_id).await
}

/// `SyncPipelineService::completePhase()`, which queues the phase's completion.
async fn complete_phase(kind: Kind, context: &Context) -> laravel::Result<()> {
    if let Some(run_id) = context.sync_run_id {
        CompleteSyncPhase {
            sync_run_id: run_id,
            phase: kind.phase(),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_body_notes_failures() {
        assert_eq!(live_body(3, 3, 0), "Probed 3 of 3 channel(s).");
        assert_eq!(live_body(1, 3, 2), "Probed 1 of 3 channel(s). (2 failed)");
    }

    #[test]
    fn parses_the_wall_clock_start() {
        assert_eq!(
            probe_start("2026-11-30 08:15:00").unwrap().to_string(),
            "2026-11-30T08:15:00"
        );
        assert!(probe_start("").is_err());
    }

    #[test]
    fn kinds_map_to_their_phases() {
        assert_eq!(Kind::from_name("live").phase(), SyncRunPhase::LiveProbe);
        assert_eq!(Kind::from_name("vod").phase(), SyncRunPhase::VodProbe);
        assert_eq!(Kind::from_name("series").phase(), SyncRunPhase::SeriesProbe);
    }
}
