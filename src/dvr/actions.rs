//! The DVR writes the API surfaces share (the Xtream DVR actions and the Dispatcharr-style
//! DVR API): `DvrRecorderService::cancel()`, deleting a recording (`releaseProxyResources()`
//! then the model's delete hooks), and creating a rule (its `created` hook scheduling it).

use laravel::db::{self, Builder, Selection, Values, col};
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;

use crate::jobs::PostProcessDvrRecording;
use crate::models::{DvrRecording, DvrRecordingRule};
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// The request's clock and settings, as the DVR writes read them.
pub struct Clock<'a> {
    /// `now()`.
    pub now: Timestamp,
    /// The app timezone.
    pub timezone: TimeZone,
    pub settings: &'a GeneralSettings,
}

impl Clock<'_> {
    /// `now()` as the editor writes it into a `timestamp without time zone` column.
    pub fn wall_clock(&self) -> Timestamp {
        app_time::wall_clock(self.now, &self.timezone)
    }

    /// The wall clock to the second, for a `timestamp` column.
    pub fn wall(&self) -> DateTime {
        app_time::to_second(self.wall_clock())
            .to_zoned_datetime(TimeZone::UTC)
            .datetime()
    }

    /// An instant to the second, for a `timestamptz` column (`UtcDateTime::forQuery()`).
    pub fn utc(at: Timestamp) -> Timestamp {
        app_time::to_second(at)
    }
}

/// A recording a cancel or delete acts on.
#[derive(db::FromRow)]
pub struct Target {
    pub id: i64,
    pub dvr_setting_id: i64,
    pub file_path: Option<String>,
    pub proxy_network_id: Option<String>,
    pub rule_id: Option<i64>,
}

impl Target {
    /// The recordings, with the columns a target reads.
    pub fn query() -> Builder {
        db::table("dvr_recordings").select([
            col("id").into(),
            col("dvr_setting_id").into(),
            col("file_path").into(),
            col("proxy_network_id").into(),
            col("dvr_recording_rule_id").alias("rule_id"),
        ] as [Selection; 5])
    }

    /// The recording with this id, as it is now.
    pub async fn find(id: i64) -> laravel::Result<Option<Self>> {
        Self::query().filter(col("id").eq(id)).first().await
    }
}

/// A rule's type, when the rule still exists.
async fn rule_type(rule_id: Option<i64>) -> laravel::Result<Option<(i64, String)>> {
    let Some(rule_id) = rule_id else {
        return Ok(None);
    };
    Ok(DvrRecordingRule::query()
        .find(rule_id)
        .await?
        .map(|rule| (rule.id, rule.r#type)))
}

/// A rule deleted (`$rule->delete()`).
pub async fn delete_rule(rule_id: i64) -> laravel::Result<()> {
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule_id))
        .delete()
        .await?;
    Ok(())
}

/// `DvrRecorderService::cancel()`: the proxy's broadcast stopped, a once rule removed, then
/// a recording with no footage cancelled outright, or one with footage stopped into
/// post-processing so what was captured is kept. The TV app hears about it, and a recording
/// with footage is post-processed a minute on unless the proxy's callback gets there first.
pub async fn cancel(clock: &Clock<'_>, target: &Target) -> laravel::Result<()> {
    let had_footage = target
        .proxy_network_id
        .as_deref()
        .is_some_and(|network| !crate::support::strings::falsy(network));
    if let Some(network) = target.proxy_network_id.as_deref().filter(|_| had_footage) {
        crate::proxy::client::stop_dvr_broadcast(network).await;
    }
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && kind == "once"
    {
        delete_rule(rule_id).await?;
    }
    let wall = clock.wall();
    let mut changes = Values::new();
    if !had_footage {
        changes = changes
            .set("status", "cancelled")
            .set("proxy_network_id", None::<String>);
    }
    DvrRecording::query()
        .filter(DvrRecording::id.eq(target.id))
        .update_values(
            changes
                .set("actual_end", Clock::utc(clock.now))
                .set("error_message", "Cancelled by user")
                .set("user_cancelled", true)
                .set("updated_at", wall),
        )
        .await?;
    if had_footage {
        // `finalizeStop()`: still recording, so into post-processing
        DvrRecording::query()
            .filter(DvrRecording::id.eq(target.id) & DvrRecording::status.is_not_in(["cancelled", "failed"]))
            .update_values(Values::new().set("status", "post_processing").set("updated_at", wall))
            .await?;
    }
    crate::dvr::events::broadcast_status(target.id, None, &clock.timezone).await;
    if !had_footage
        && let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && matches!(kind.as_str(), "once" | "manual")
    {
        // The `updated` hook: a cancelled recording's spent one-shot rule goes
        delete_rule(rule_id).await?;
    }
    crate::dvr::recording::notify_tv(target.id, "Recording Cancelled", "warning", &clock.timezone).await?;
    if had_footage {
        // `finalizeStop()`'s fallback, a minute on, in case the proxy's callback never comes
        PostProcessDvrRecording::queue(target.id, 60).await?;
    }
    Ok(())
}

/// A recording deleted: its proxy resources released (`releaseProxyResources()`), its rule
/// removed when spent, the row deleted and the deletion broadcast, then its file and the
/// library items made from it deleted (the model's `deleting` hook).
pub async fn delete(clock: &Clock<'_>, target: &Target) -> laravel::Result<()> {
    if let Some(network) = target
        .proxy_network_id
        .as_deref()
        .filter(|network| !crate::support::strings::falsy(network))
    {
        crate::proxy::client::cleanup_dvr_broadcast(network).await;
    }
    let event = crate::dvr::events::recorded(target.id, &clock.timezone).await?;
    // The library items made from the recording (`vodChannel`, `vodEpisode`)
    let vod_channel = db::table("channels")
        .filter(col("dvr_recording_id").eq(target.id) & col("is_aio_failover_clone").eq(false))
        .value::<i64>("id")
        .await?;
    let vod_episode = db::table("episodes")
        .filter(col("dvr_recording_id").eq(target.id))
        .value::<i64>("id")
        .await?;
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await? {
        let has_siblings = DvrRecording::query()
            .filter(DvrRecording::dvr_recording_rule_id.eq(rule_id) & DvrRecording::id.ne(target.id))
            .exists()
            .await?;
        if matches!(kind.as_str(), "once" | "manual") || !has_siblings {
            delete_rule(rule_id).await?;
        }
    }
    DvrRecording::query()
        .filter(DvrRecording::id.eq(target.id))
        .delete()
        .await?;
    if let Some(event) = event {
        event.send(Some("deleted"), &clock.timezone).await;
    }
    crate::dvr::files::cleanup(&crate::dvr::files::Deleted {
        recording_id: target.id,
        dvr_setting_id: target.dvr_setting_id,
        file_path: target.file_path.clone(),
        vod_channel_id: vod_channel,
        vod_episode_id: vod_episode,
    })
    .await?;
    Ok(())
}

/// `DvrRecordingRule::create()`: the rule inserted with its timestamps, then (enabled)
/// scheduled at once by its `created` hook.
pub async fn create_rule(clock: &Clock<'_>, attributes: Values) -> laravel::Result<DvrRecordingRule> {
    let wall = clock.wall();
    let id = db::table("dvr_recording_rules")
        .insert_get_id(attributes.set("updated_at", wall).set("created_at", wall), "id")
        .await?;
    let rule = DvrRecordingRule::query()
        .find(id)
        .await?
        .ok_or_else(|| laravel::Error::msg("the new rule is missing"))?;
    if rule.enabled {
        crate::dvr::scheduler::Scheduler {
            now: clock.now,
            timezone: clock.timezone.clone(),
            settings: clock.settings,
        }
        .schedule_rule_immediately(&rule)
        .await;
    }
    Ok(rule)
}

/// Keeps the rules and scheduled recordings pinned to channels about to be deleted on a channel
/// (#1928). The foreign keys' `ON DELETE SET NULL` would unpin them, and a series rule without a
/// pin matches every channel of its playlist. Each moves to the channel of the same playlist that
/// a series rule's scope matches it by (the same title, else name), preferring the same tvg-id: a
/// sync gives a channel whose group or name changed a new row. A series rule left with no pin at
/// all is switched off instead, and its owner told.
pub async fn release_channels(ids: &[i64], timezone: &TimeZone) -> laravel::Result<()> {
    use crate::models::Channel;
    use std::collections::{HashMap, HashSet};

    if ids.is_empty() {
        return Ok(());
    }
    let deleted: HashSet<i64> = ids.iter().copied().collect();
    let mut rules = Vec::new();
    let mut recordings = Vec::new();
    for chunk in ids.chunks(1000) {
        rules.extend(
            DvrRecordingRule::query()
                .filter(col("channel_id").is_in(chunk.to_vec()) | col("source_channel_id").is_in(chunk.to_vec()))
                .get()
                .await?,
        );
        recordings.extend(
            db::table("dvr_recordings")
                .select(["id", "channel_id"])
                .filter(col("channel_id").is_in(chunk.to_vec()) & col("status").eq("scheduled"))
                .get::<(i64, Option<i64>)>()
                .await?,
        );
    }
    if rules.is_empty() && recordings.is_empty() {
        return Ok(());
    }

    let label = |channel: &Channel| {
        channel
            .title
            .clone()
            .filter(|title| !crate::support::strings::falsy(title))
            .or_else(|| channel.name.clone())
            .unwrap_or_default()
    };
    // The deleted channel's stand-in (None when there's none), and its name for the notification
    let mut replacements: HashMap<i64, (Option<i64>, String)> = HashMap::new();
    let pinned = rules
        .iter()
        .flat_map(|rule| [rule.channel_id, rule.source_channel_id])
        .chain(recordings.iter().map(|(_, channel_id)| *channel_id))
        .flatten()
        .filter(|id| deleted.contains(id));
    for channel_id in pinned.collect::<HashSet<_>>() {
        let Some(channel) = Channel::query().filter(Channel::id.eq(channel_id)).first().await? else {
            continue;
        };
        let name = label(&channel);
        let mut stand_in = None;
        if let (Some(playlist_id), false) = (channel.playlist_id, name.is_empty()) {
            stand_in = Channel::query()
                .filter(
                    Channel::playlist_id.eq(playlist_id)
                        & Channel::is_aio_failover_clone.eq(false)
                        & (Channel::title.eq(name.clone()) | Channel::name.eq(name.clone())),
                )
                .get()
                .await?
                .into_iter()
                .filter(|candidate| !deleted.contains(&candidate.id) && label(candidate) == name)
                .max_by_key(|candidate| {
                    (
                        candidate.stream_id.is_some() && candidate.stream_id == channel.stream_id,
                        candidate.enabled.unwrap_or(false),
                        std::cmp::Reverse(candidate.id),
                    )
                })
                .map(|candidate| candidate.id);
        }
        replacements.insert(channel_id, (stand_in, name));
    }
    let moved = |id: Option<i64>| match id {
        Some(id) if deleted.contains(&id) => (true, replacements.get(&id).and_then(|(stand_in, _)| *stand_in)),
        _ => (false, id),
    };

    let now = app_time::now(timezone);
    for rule in rules {
        let (channel_moved, channel_id) = moved(rule.channel_id);
        let (source_moved, source_channel_id) = moved(rule.source_channel_id);
        let mut values = Values::new().set("updated_at", now);
        if channel_moved {
            values = values.set("channel_id", channel_id);
        }
        if source_moved {
            values = values.set("source_channel_id", source_channel_id);
        }
        let unpinned = channel_id.is_none() && source_channel_id.is_none() && rule.epg_channel_id.is_none();
        let paused = unpinned && rule.enabled && rule.r#type == "series";
        if paused {
            values = values.set("enabled", false);
        }
        DvrRecordingRule::query()
            .filter(col("id").eq(rule.id))
            .update_values(values)
            .await?;
        if paused && let Some(user_id) = rule.user_id {
            let channel = rule
                .channel_id
                .or(rule.source_channel_id)
                .and_then(|id| replacements.get(&id))
                .map(|(_, name)| name.as_str())
                .unwrap_or_default();
            crate::notifications::Notification::warning()
                .title("Recording rule switched off")
                .body(format!(
                    "\"{}\" recorded only on {channel}, which was removed. Without a channel it would record on every channel, so it was switched off: pick its channel and switch it back on.",
                    rule.series_title.as_deref().unwrap_or_default()
                ))
                .send_to(user_id)
                .await?;
        }
    }
    for (recording_id, pinned) in recordings {
        if let (true, Some(channel_id)) = moved(pinned) {
            DvrRecording::query()
                .filter(col("id").eq(recording_id))
                .update_values(Values::new().set("channel_id", channel_id).set("updated_at", now))
                .await?;
        }
    }
    Ok(())
}
