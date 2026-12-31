//! `DvrOverviewTool` and `DvrScheduleTool`: what the DVR is recording, has scheduled and has
//! failed, its rules and capacity, and the TV guide of the user's mapped channels, from which it
//! records a programme or a series. Guide times are the app timezone's wall clock, as the
//! `epg_programmes` columns hold them.

use std::collections::HashMap;

use futures_util::future::BoxFuture;
use laravel::db::{self, Condition, col};
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use crate::copilot::{Context, Tool, integer, schema, string};
use crate::dvr::browse::{Browse, Recorded, SeriesOptions};
use crate::models::{DvrRecordingRule, DvrSetting};
use crate::support::app_time;
use laravel::lang;

/// `S01E02` for a programme or recording with both numbers.
fn episode_code(season: Option<i16>, episode: Option<i16>) -> String {
    match (season, episode) {
        (Some(season), Some(episode)) => format!(" S{season:02}E{episode:02}"),
        _ => String::new(),
    }
}

/// A positive integer argument (`(int) $value > 0`).
fn positive(arguments: &Value, name: &str) -> Option<i64> {
    integer(arguments, name).filter(|value| *value > 0)
}

/// `dvrSetting->owner()->name` for each of `ids`.
async fn owner_names(ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    crate::http::handlers::ui::dvr::recordings::owner_names(ids).await
}

/// Each channel's `name`, by id.
async fn channel_names(ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    let rows: Vec<(i64, Option<String>)> = db::table("channels")
        .select(["id", "name"])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows.into_iter().filter_map(|(id, name)| Some((id, name?))).collect())
}

#[derive(db::FromRow)]
struct RecordingRow {
    id: i64,
    status: String,
    title: String,
    subtitle: Option<String>,
    season: Option<i16>,
    episode: Option<i16>,
    channel_id: Option<i64>,
    scheduled_start: Timestamp,
    scheduled_end: Timestamp,
    file_size_bytes: Option<i64>,
    error_message: Option<String>,
}

const RECORDING_COLUMNS: [&str; 11] = [
    "id",
    "status",
    "title",
    "subtitle",
    "season",
    "episode",
    "channel_id",
    "scheduled_start",
    "scheduled_end",
    "file_size_bytes",
    "error_message",
];

async fn recordings(condition: Condition, newest_first: bool, limit: u64) -> laravel::Result<Vec<RecordingRow>> {
    let query = db::table("dvr_recordings")
        .select(RECORDING_COLUMNS)
        .filter(condition)
        .limit(limit);
    let query = if newest_first {
        query.order_by(col("updated_at").desc())
    } else {
        query.order_by(col("scheduled_start").asc())
    };
    query.get().await
}

/// `formatRecording()`.
fn format_recording(
    recording: &RecordingRow,
    channels: &HashMap<i64, String>,
    timezone: &TimeZone,
    include_error: bool,
) -> String {
    let mut title = recording.title.clone();
    title += &episode_code(recording.season, recording.episode);
    if let Some(subtitle) = recording.subtitle.as_deref().filter(|subtitle| !subtitle.is_empty()) {
        title += &format!(" - {subtitle}");
    }
    let channel = recording
        .channel_id
        .and_then(|id| channels.get(&id))
        .map_or("Unknown channel", String::as_str);
    let at = |at: Timestamp| {
        at.to_zoned_datetime(timezone.clone())
            .strftime("%Y-%m-%d %H:%M")
            .to_string()
    };
    let mut line = format!(
        "#{} [{}] {title} | {channel} | {} → {}",
        recording.id,
        recording.status,
        at(recording.scheduled_start),
        at(recording.scheduled_end)
    );
    line += &episode_code(recording.season, recording.episode).replace(' ', " | ");
    if let Some(bytes) = recording.file_size_bytes.filter(|bytes| *bytes > 0) {
        line += &format!(" | {:.1} MB", bytes as f64 / 1024.0 / 1024.0);
    }
    if include_error && let Some(error) = recording.error_message.as_deref().filter(|error| !error.is_empty()) {
        line += &format!(" | Error: {}", error.chars().take(120).collect::<String>());
    }
    line
}

async fn format_recordings(
    rows: &[RecordingRow],
    timezone: &TimeZone,
    include_error: bool,
) -> laravel::Result<Vec<String>> {
    let channels = channel_names(rows.iter().filter_map(|row| row.channel_id).collect()).await?;
    Ok(rows
        .iter()
        .map(|row| format_recording(row, &channels, timezone, include_error))
        .collect())
}

/// The answer to a user who may not open the DVR's pages.
const NOT_PERMITTED: &str = "The user doesn't have the permission to use the DVR.";

pub struct Overview;

const VIEWS: [&str; 4] = ["status", "rules", "capacity", "recent"];
const STATUSES: [&str; 6] = [
    "scheduled",
    "recording",
    "post_processing",
    "completed",
    "failed",
    "cancelled",
];

impl Tool for Overview {
    fn name(&self) -> &'static str {
        "dvr_overview"
    }

    fn label(&self) -> &'static str {
        "Check the DVR"
    }

    fn description(&self, _: &Context) -> String {
        "Get an overview of the DVR system. Valid views: \"status\" (currently recording + upcoming + recent failures), \"rules\" (active recording rules), \"capacity\" (concurrent slots + disk usage per DVR setting), \"recent\" (latest recordings). Defaults to \"status\".".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "view": {"type": "string", "description": "The overview view to return. Must be one of: status, rules, capacity, recent. Default: status"},
                "limit": {"type": "integer", "description": "Maximum number of records to return (default: 10, max: 50)"},
                "status_filter": {"type": "string", "description": "For \"recent\" view, filter by status: scheduled, recording, post_processing, completed, failed, cancelled"},
            }),
            &[],
        )
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            if !context.user.has_permission("use_dvr") {
                return Ok(NOT_PERMITTED.into());
            }
            let view = string(&arguments, "view")
                .unwrap_or_else(|| "status".into())
                .to_lowercase();
            let limit = integer(&arguments, "limit").unwrap_or(10).clamp(1, 50) as u64;
            let status = string(&arguments, "status_filter").map(|status| status.to_lowercase());
            if !VIEWS.contains(&view.as_str()) {
                return Ok(format!("Invalid view '{view}'. Valid views: {}.", VIEWS.join(", ")));
            }
            let user_id = context.user.id;
            let timezone = context.settings.timezone();
            match view.as_str() {
                "rules" => rules_overview(user_id, limit).await,
                "capacity" => capacity_overview(user_id).await,
                "recent" => {
                    let mut condition = col("user_id").eq(user_id);
                    if let Some(status) = &status {
                        if !STATUSES.contains(&status.as_str()) {
                            return Ok(format!(
                                "Invalid status_filter: '{status}'. Use: scheduled, recording, post_processing, completed, failed, cancelled."
                            ));
                        }
                        condition &= col("status").eq(status.as_str());
                    }
                    let rows = recordings(condition, true, limit).await?;
                    let mut lines = vec!["Recent Recordings".to_owned(), String::new()];
                    if rows.is_empty() {
                        let filter = status.map(|status| format!(" (status: {status})")).unwrap_or_default();
                        lines.push(format!("No recordings found{filter}."));
                    } else {
                        lines.extend(format_recordings(&rows, &timezone, false).await?);
                    }
                    Ok(lines.join("\n"))
                }
                _ => status_overview(user_id, limit, &timezone).await,
            }
        })
    }
}

async fn status_overview(user_id: i64, limit: u64, timezone: &TimeZone) -> laravel::Result<String> {
    let mine = || col("user_id").eq(user_id);
    let sections = [
        (
            "=== Currently Recording ===",
            recordings(mine() & col("status").eq("recording"), false, 1000).await?,
            "Nothing is currently recording.",
            false,
        ),
        (
            "=== Upcoming Schedule ===",
            recordings(mine() & col("status").eq("scheduled"), false, limit).await?,
            "No upcoming recordings.",
            false,
        ),
        (
            "=== Recent Failures ===",
            recordings(mine() & col("status").eq("failed"), true, limit).await?,
            "No recent failures.",
            true,
        ),
    ];
    let mut lines = vec!["DVR Status Overview".to_owned(), String::new()];
    let count = sections.len();
    for (index, (heading, rows, empty, errors)) in sections.into_iter().enumerate() {
        lines.push(heading.to_owned());
        if rows.is_empty() {
            lines.push(empty.to_owned());
        } else {
            lines.extend(format_recordings(&rows, timezone, errors).await?);
        }
        if index + 1 < count {
            lines.push(String::new());
        }
    }
    Ok(lines.join("\n"))
}

async fn rules_overview(user_id: i64, limit: u64) -> laravel::Result<String> {
    let active = || {
        DvrRecordingRule::query()
            .filter(DvrRecordingRule::user_id.eq(user_id))
            .filter(DvrRecordingRule::enabled.eq(true))
    };
    let rules = active()
        .order_by(DvrRecordingRule::priority.desc())
        .order_by(DvrRecordingRule::id.asc())
        .limit(limit)
        .get()
        .await?;
    let mut lines = vec!["DVR Recording Rules".to_owned(), String::new()];
    if rules.is_empty() {
        lines.push("No active recording rules found.".to_owned());
        return Ok(lines.join("\n"));
    }
    let channels = channel_names(rules.iter().filter_map(|rule| rule.channel_id).collect()).await?;
    let owners = owner_names(rules.iter().map(|rule| rule.dvr_setting_id).collect()).await?;
    let counts: Vec<(i64, i64)> = db::table("dvr_recordings")
        .select(["dvr_recording_rule_id"])
        .add_select([db::raw!("COUNT(*)::bigint").alias("count")])
        .filter(col("dvr_recording_rule_id").is_in(rules.iter().map(|rule| rule.id).collect::<Vec<_>>()))
        .group_by(["dvr_recording_rule_id"])
        .get()
        .await?;
    let counts: HashMap<i64, i64> = counts.into_iter().collect();
    for rule in &rules {
        let kind = lang::get!(&match rule.r#type.as_str() {
            "once" => "Once".to_owned(),
            "series" => "Series".to_owned(),
            other => {
                let mut label = other.to_owned();
                label[..1].make_ascii_uppercase();
                label
            }
        });
        let mut line = format!("#{} [{kind}] ", rule.id);
        match rule.r#type.as_str() {
            "series" => {
                let mode = crate::models::DVR_SERIES_MODES
                    .iter()
                    .find(|(value, _)| *value == rule.series_mode)
                    .map_or(rule.series_mode.clone(), |(_, label)| lang::get!(label));
                line += &format!(
                    "{} - mode: {mode}",
                    rule.series_title.clone().unwrap_or_else(|| "(no title)".into())
                );
            }
            "once" if rule.programme_id.as_deref().is_some_and(|id| !id.is_empty()) => {
                line += &format!("Once - programme #{}", rule.programme_id.clone().unwrap_or_default());
            }
            _ => line += "Manual",
        }
        let channel = rule
            .channel_id
            .and_then(|id| channels.get(&id).cloned())
            .unwrap_or_else(|| "Any channel".into());
        let owner = owners
            .get(&rule.dvr_setting_id)
            .cloned()
            .unwrap_or_else(|| format!("DVR #{}", rule.dvr_setting_id));
        line += &format!(
            " | {channel} | {owner} | priority: {} | recordings: {}",
            rule.priority,
            counts.get(&rule.id).copied().unwrap_or(0)
        );
        if rule.new_only {
            line += " | new-only";
        }
        lines.push(line);
    }
    lines.push(String::new());
    lines.push(format!("Total active rules: {}", active().count().await?));
    Ok(lines.join("\n"))
}

async fn capacity_overview(user_id: i64) -> laravel::Result<String> {
    let settings = DvrSetting::query()
        .filter(DvrSetting::user_id.eq(user_id))
        .get()
        .await?;
    let mut lines = vec!["DVR Capacity Overview".to_owned(), String::new()];
    if settings.is_empty() {
        lines.push("No DVR settings found.".to_owned());
        return Ok(lines.join("\n"));
    }
    let owners = owner_names(settings.iter().map(|setting| setting.id).collect()).await?;
    for setting in &settings {
        let name = owners
            .get(&setting.id)
            .cloned()
            .unwrap_or_else(|| format!("DVR Setting #{}", setting.id));
        lines.push(format!("--- {name} ---"));
        let scope = || col("user_id").eq(user_id) & col("dvr_setting_id").eq(setting.id);
        let active = db::table("dvr_recordings")
            .filter(scope() & col("status").is_in(["recording", "post_processing"]))
            .count()
            .await?;
        lines.push(format!(
            "Concurrent: {active} / {} active",
            setting.max_concurrent_recordings
        ));
        let bytes =
            crate::xtream::dvr::used_bytes(col("r.user_id").eq(user_id) & col("r.dvr_setting_id").eq(setting.id))
                .await?;
        let gigabytes = (bytes as f64 / 1024.0 / 1024.0 / 1024.0 * 100.0).round() / 100.0;
        match setting.global_disk_quota_gb.filter(|quota| *quota > 0) {
            Some(quota) => {
                let percent = (gigabytes / f64::from(quota) * 100.0 * 10.0).round() / 10.0;
                lines.push(format!("Disk: {gigabytes} GB / {quota} GB ({percent}%)"));
            }
            None => lines.push(format!("Disk: {gigabytes} GB used (no quota set)")),
        }
        let statuses: Vec<(String, i64)> = db::table("dvr_recordings")
            .select(["status"])
            .add_select([db::raw!("COUNT(*)::bigint").alias("count")])
            .filter(scope())
            .group_by(["status"])
            .get()
            .await?;
        if !statuses.is_empty() {
            let statuses: Vec<String> = statuses
                .into_iter()
                .map(|(status, count)| format!("{status}: {count}"))
                .collect();
            lines.push(format!("Recordings: {}", statuses.join(", ")));
        }
        lines.push(String::new());
    }
    Ok(lines.join("\n"))
}

pub struct Schedule;

const ACTIONS: &str = "\"now_playing\", \"search\", \"around\", \"channel_schedule\", \"schedule_once\", \"schedule_series\", \"delete_rule\", or \"remind\"";
const RECORD_HINT: &str = "Call schedule_once with a programme_id to record, or remind to set a reminder.";

#[derive(db::FromRow)]
struct ProgrammeRow {
    id: i64,
    title: String,
    description: Option<String>,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    season: Option<i16>,
    episode: Option<i16>,
    is_new: bool,
    channel_display_name: Option<String>,
}

impl ProgrammeRow {
    fn matches(&self, query: &str) -> bool {
        self.title.to_lowercase().contains(query)
            || self
                .description
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
                .contains(query)
    }

    fn end(&self) -> Timestamp {
        self.end_time.unwrap_or(self.start_time)
    }
}

/// A wall-clock reading (a column's, or now's) as `2026-12-14 20:00`, or `20:00` for `short`.
fn wall(at: Timestamp, short: bool) -> String {
    at.strftime(if short { "%H:%M" } else { "%Y-%m-%d %H:%M" }).to_string()
}

/// The guide rows of the user's channels mapped to an EPG channel (`epg_programmes` joined to
/// `epg_channels` and the user's `channels`), with the EPG channel's display name.
fn guide(user_id: i64) -> db::Builder {
    db::table("epg_programmes as p")
        .join(
            "epg_channels as ec",
            col("ec.channel_id").eq(col("p.epg_channel_id")) & col("ec.epg_id").eq(col("p.epg_id")),
        )
        .join("channels as c", col("c.epg_channel_id").eq(col("ec.id")))
        .select([
            col("p.id").into(),
            col("p.title").into(),
            col("p.description").into(),
            col("p.start_time").into(),
            col("p.end_time").into(),
            col("p.season").into(),
            col("p.episode").into(),
            col("p.is_new").into(),
            col("ec.display_name").alias("channel_display_name"),
        ] as [db::Selection; 9])
        .filter(col("c.user_id").eq(user_id))
}

/// `resolveChannelIdForUser()`: the user's first channel whose EPG channel's display name or
/// name has `name`.
async fn channel_id(name: &str, user_id: i64) -> laravel::Result<Option<i64>> {
    db::table("channels")
        .join(
            "epg_channels",
            col("epg_channels.id").eq(col("channels.epg_channel_id")),
        )
        .filter(col("channels.user_id").eq(user_id))
        .filter(col("epg_channels.display_name").contains(name) | col("epg_channels.name").contains(name))
        .value::<i64>("channels.id")
        .await
}

/// `normalizeTimeWindow()`.
fn time_window(arguments: &Value) -> &'static str {
    match string(arguments, "time_window")
        .map(|window| window.to_lowercase())
        .as_deref()
    {
        Some("today") => "today",
        Some("tomorrow") => "tomorrow",
        _ => "this_week",
    }
}

/// A day's end (or start) on the wall clock.
fn day_bound(now: Timestamp, days: i64, end: bool) -> Timestamp {
    let date = now
        .to_zoned_datetime(TimeZone::UTC)
        .date()
        .checked_add(days.days())
        .unwrap_or_else(|_| now.to_zoned_datetime(TimeZone::UTC).date());
    let at: DateTime = if end {
        date.at(23, 59, 59, 0)
    } else {
        date.at(0, 0, 0, 0)
    };
    at.to_zoned_datetime(TimeZone::UTC)
        .map(|zoned| zoned.timestamp())
        .unwrap_or(now)
}

/// `resolveWindowBounds()`, on the wall clock.
fn window_bounds(window: &str, airing: Option<Timestamp>, now: Timestamp) -> (Timestamp, Timestamp) {
    if let Some(airing) = airing {
        return (
            airing.checked_sub(6.hours()).unwrap_or(airing),
            airing.checked_add(12.hours()).unwrap_or(airing),
        );
    }
    match window {
        "today" => (now, day_bound(now, 0, true)),
        "tomorrow" => (day_bound(now, 1, false), day_bound(now, 1, true)),
        _ => (now, now.checked_add((7 * 24).hours()).unwrap_or(now)),
    }
}

/// `describeTimeWindow()`.
fn describe_window(window: &str, airing: Option<Timestamp>) -> String {
    if let Some(airing) = airing {
        return format!("around {}", wall(airing, false));
    }
    match window {
        "today" => "today".into(),
        "tomorrow" => "tomorrow".into(),
        _ => "in the next 7 days".into(),
    }
}

/// `airing_time`, as the app's wall clock: an instant with an offset, or a local time.
fn airing_time(text: &str, timezone: &TimeZone) -> Option<Timestamp> {
    if let Ok(at) = text.parse::<Timestamp>() {
        return Some(app_time::wall_clock(at, timezone));
    }
    let local: DateTime = text.parse().ok()?;
    local
        .to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|zoned| zoned.timestamp())
}

impl Tool for Schedule {
    fn name(&self) -> &'static str {
        "dvr_schedule"
    }

    fn label(&self) -> &'static str {
        "Check the TV guide"
    }

    fn description(&self, _: &Context) -> String {
        "Browse the live EPG TV guide and schedule DVR recordings. Use this tool for any question about what is on TV - what is on right now, what is on later today/tomorrow/this week, what is on around a specific show, or full channel schedules. Time-window filters (\"today\", \"tomorrow\", \"this_week\") keep results focused. Can also create, list, and delete DVR recording rules. Valid actions: \"now_playing\" (what is on right now on a channel), \"search\" (upcoming programmes by title/keyword, optionally filtered by channel and time window), \"around\" (programmes airing before and after a specific show on a channel - the right tool for \"what is on WE TV around Love After Lockup later today\"), \"channel_schedule\" (full schedule for a channel), \"schedule_once\" (record a specific programme), \"schedule_series\" (record a series), \"delete_rule\" (delete a recording rule), \"remind\" (create a one-shot recording as a reminder).".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({
                "action": {"type": "string", "description": "The action to perform: now_playing, search, around, channel_schedule, schedule_once, schedule_series, delete_rule, or remind"},
                "query": {"type": "string", "description": "Search keyword to find programmes by title/description (required for search and around actions)"},
                "channel": {"type": "string", "description": "Channel name to filter by (required for now_playing, around, and channel_schedule; optional for search). Matches display_name or name of an EPG channel the user has mapped to a Channel."},
                "time_window": {"type": "string", "description": "Time window for search/around/channel_schedule results. One of: \"today\" (now until midnight), \"tomorrow\" (full next day), \"this_week\" (next 7 days, default)."},
                "airing_time": {"type": "string", "description": "Optional ISO 8601 datetime anchor for the around action. If provided, the matched programme is the one starting nearest to this time. (optional for around)"},
                "context_before": {"type": "integer", "description": "For the around action: number of programmes to show BEFORE the matched show on the same channel. Default: 2."},
                "context_after": {"type": "integer", "description": "For the around action: number of programmes to show AFTER the matched show on the same channel. Default: 3."},
                "programme_id": {"type": "integer", "description": "The EpgProgramme ID to record once (required for schedule_once and remind actions)"},
                "title": {"type": "string", "description": "Series title for the recording rule (required for schedule_series action)"},
                "rule_id": {"type": "integer", "description": "The DvrRecordingRule ID to delete (required for delete_rule action)"},
                "dvr_setting_id": {"type": "integer", "description": "The DVR setting ID to use. Omit to see a list of available settings."},
                "series_mode": {"type": "string", "description": "Series mode: all, new_only, unique_se. Default: all. (optional for schedule_series)"},
                "channel_id": {"type": "integer", "description": "Specific channel ID to pin the series rule to. Omit for \"any channel\". (optional for schedule_series)"},
            }),
            &[],
        )
    }

    /// The guide's text comes from providers, so what it leads the model to record or delete
    /// waits for the user. A recording without a DVR setting only lists them.
    fn approval(&self, arguments: &Value) -> Option<String> {
        let picked = positive(arguments, "dvr_setting_id").is_some();
        match string(arguments, "action")?.to_lowercase().as_str() {
            "schedule_once" | "remind" if picked => Some(lang::get!("This schedules a DVR recording.")),
            "schedule_series" if picked => Some(lang::get!("This records a series whenever it airs.")),
            "delete_rule" => Some(lang::get!("This deletes a DVR recording rule.")),
            _ => None,
        }
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let Some(action) = string(&arguments, "action").map(|action| action.to_lowercase()) else {
                return Ok(format!("Missing required parameter: action. Use {ACTIONS}."));
            };
            let user_id = context.user.id;
            let timezone = context.settings.timezone();
            // The guide is anyone's to ask about
            let records = ["schedule_once", "remind", "schedule_series", "delete_rule"].contains(&action.as_str());
            if records && !context.user.has_permission("use_dvr") {
                return Ok(NOT_PERMITTED.into());
            }
            match action.as_str() {
                "now_playing" => now_playing(&arguments, user_id, &timezone).await,
                "search" => search(&arguments, user_id, &timezone).await,
                "around" => around(&arguments, user_id, &timezone).await,
                "channel_schedule" => channel_schedule(&arguments, user_id, &timezone).await,
                "schedule_once" | "remind" => record_once(&arguments, user_id, &timezone, action == "remind").await,
                "schedule_series" => schedule_series(&arguments, user_id, &timezone).await,
                "delete_rule" => delete_rule(&arguments, user_id).await,
                _ => Ok(format!("Unknown action: {action}. Use {ACTIONS}.")),
            }
        })
    }
}

async fn now_playing(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<String> {
    let Some(channel) = string(arguments, "channel") else {
        return Ok("Missing required parameter: channel. Provide a channel name for now_playing action.".into());
    };
    let Some(channel_id) = channel_id(&channel, user_id).await? else {
        return Ok(format!("No channel found matching '{channel}' in your playlists."));
    };
    let now = app_time::now(timezone);
    let programmes: Vec<ProgrammeRow> = guide(user_id)
        .filter(col("c.id").eq(channel_id) & col("p.start_time").le(now) & col("p.end_time").ge(now))
        .order_by(col("p.start_time").asc())
        .get()
        .await?;
    if programmes.is_empty() {
        return Ok(format!("Nothing is currently airing on '{channel}'."));
    }
    let mut lines = vec![format!("Currently playing on {channel}:"), String::new()];
    for programme in &programmes {
        lines.push(format!(
            "  #{} {}{} | {} → {}",
            programme.id,
            programme.title,
            episode_code(programme.season, programme.episode),
            wall(programme.start_time, true),
            wall(programme.end(), true)
        ));
    }
    lines.push(String::new());
    lines.push(RECORD_HINT.into());
    Ok(lines.join("\n"))
}

async fn search(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<String> {
    let query = string(arguments, "query").unwrap_or_default();
    let channel = string(arguments, "channel").unwrap_or_default();
    let window = time_window(arguments);
    if query.is_empty() && channel.is_empty() {
        return Ok("Missing required parameter: provide either query or channel for search action.".into());
    }
    let (start, end) = window_bounds(window, None, app_time::now(timezone));
    let include_disabled = match positive(arguments, "dvr_setting_id") {
        Some(id) => DvrSetting::query()
            .filter(DvrSetting::id.eq(id) & DvrSetting::user_id.eq(user_id))
            .first()
            .await?
            .is_some_and(|setting| setting.include_disabled_channels),
        None => false,
    };
    let mut builder = guide(user_id).filter(col("p.start_time").ge(start) & col("p.start_time").le(end));
    if !channel.is_empty() {
        let Some(channel_id) = channel_id(&channel, user_id).await? else {
            return Ok(format!("No channel found matching '{channel}' in your playlists."));
        };
        builder = builder.filter(col("c.id").eq(channel_id));
    }
    if !query.is_empty() {
        builder = builder.filter(col("p.title").contains(&query) | col("p.description").contains(&query));
    }
    if !include_disabled {
        builder = builder.filter(col("c.enabled").eq(true));
    }
    let programmes: Vec<ProgrammeRow> = builder.order_by(col("p.start_time").asc()).limit(15).get().await?;
    let label = describe_window(window, None);
    if programmes.is_empty() {
        let filter = if channel.is_empty() {
            String::new()
        } else {
            format!(" on '{channel}'")
        };
        return Ok(format!(
            "No upcoming programmes found matching '{query}'{filter} {label}."
        ));
    }
    let filter = if channel.is_empty() {
        String::new()
    } else {
        format!(" on {channel}")
    };
    let mut lines = vec![
        format!("Upcoming programmes matching '{query}'{filter} ({label}):"),
        String::new(),
    ];
    for programme in &programmes {
        lines.push(format!(
            "  #{} {}{} | {} | {} → {}",
            programme.id,
            programme.title,
            episode_code(programme.season, programme.episode),
            programme.channel_display_name.as_deref().unwrap_or("Unknown"),
            wall(programme.start_time, false),
            wall(programme.end(), true)
        ));
    }
    lines.push(String::new());
    lines.push(format!(
        "{RECORD_HINT} Use the around action to see what is airing before and after a specific show on a channel."
    ));
    Ok(lines.join("\n"))
}

async fn around(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<String> {
    let query = string(arguments, "query").unwrap_or_default();
    let channel = string(arguments, "channel").unwrap_or_default();
    let window = time_window(arguments);
    let before = integer(arguments, "context_before").unwrap_or(2).clamp(0, 20) as usize;
    let after = integer(arguments, "context_after").unwrap_or(3).clamp(0, 20) as usize;
    if query.is_empty() {
        return Ok("Missing required parameter: query (required for around action). Provide the title or keyword of the show to anchor on.".into());
    }
    if channel.is_empty() {
        return Ok("Missing required parameter: channel (required for around action). Provide the channel name (e.g. \"WE TV\").".into());
    }
    let Some(channel_id) = channel_id(&channel, user_id).await? else {
        return Ok(format!("No channel found matching '{channel}' in your playlists."));
    };
    let airing = match string(arguments, "airing_time") {
        Some(text) => match airing_time(&text, timezone) {
            Some(at) => Some(at),
            None => {
                return Ok(format!(
                    "Could not parse airing_time '{text}'. Use ISO 8601 format like 2026-06-05T20:00:00Z."
                ));
            }
        },
        None => None,
    };
    let now = app_time::now(timezone);
    let (start, end) = window_bounds(window, airing, now);
    let programmes: Vec<ProgrammeRow> = guide(user_id)
        .filter(col("c.id").eq(channel_id) & col("c.enabled").eq(true))
        .filter(col("p.end_time").ge(start) & col("p.start_time").le(end))
        .order_by(col("p.start_time").asc())
        .get()
        .await?;
    let label = describe_window(window, airing);
    if programmes.is_empty() {
        return Ok(format!("No programmes found for '{channel}' {label}."));
    }
    // `locateMatchedProgramme()`: nearest the anchor when given, else the first match
    let lower = query.to_lowercase();
    let nearest = airing.and_then(|airing| {
        programmes
            .iter()
            .enumerate()
            .filter(|(_, programme)| programme.matches(&lower))
            .min_by_key(|(_, programme)| (programme.start_time.as_second() - airing.as_second()).abs())
            .map(|(index, _)| index)
    });
    let Some(matched) = nearest.or_else(|| programmes.iter().position(|programme| programme.matches(&lower))) else {
        return Ok(format!(
            "Found programmes for '{channel}' {label}, but none match '{query}'. Try a broader search with action=search."
        ));
    };
    let first = matched.saturating_sub(before);
    let last = (matched + after).min(programmes.len() - 1);
    let mut lines = vec![format!("Programmes around '{query}' on {channel}:"), String::new()];
    for (index, programme) in programmes.iter().enumerate().take(last + 1).skip(first) {
        let marker = if index == matched { '▶' } else { ' ' };
        let new = if programme.is_new { " [NEW]" } else { "" };
        let live = if programme.start_time <= now && programme.end() >= now {
            " (on now)"
        } else {
            ""
        };
        lines.push(format!(
            "  {marker} #{} {}{}{new}{live} | {} → {}",
            programme.id,
            programme.title,
            episode_code(programme.season, programme.episode),
            wall(programme.start_time, false),
            wall(programme.end(), true)
        ));
    }
    lines.push(String::new());
    lines.push(format!("{RECORD_HINT} The ▶ marker shows the matched programme."));
    Ok(lines.join("\n"))
}

async fn channel_schedule(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<String> {
    let Some(channel) = string(arguments, "channel") else {
        return Ok("Missing required parameter: channel. Provide a channel name for channel_schedule action.".into());
    };
    let window = time_window(arguments);
    let Some(channel_id) = channel_id(&channel, user_id).await? else {
        return Ok(format!("No channel found matching '{channel}' in your playlists."));
    };
    let now = app_time::now(timezone);
    let (start, end) = window_bounds(window, None, now);
    let programmes: Vec<ProgrammeRow> = guide(user_id)
        .filter(col("c.id").eq(channel_id))
        .filter(col("p.end_time").ge(start) & col("p.start_time").le(end))
        .order_by(col("p.start_time").asc())
        .limit(30)
        .get()
        .await?;
    let label = describe_window(window, None);
    if programmes.is_empty() {
        return Ok(format!("No programmes found for '{channel}' {label}."));
    }
    let mut lines = vec![format!("Schedule for {channel} ({label}):"), String::new()];
    for programme in &programmes {
        let new = if programme.is_new { " [NEW]" } else { "" };
        let live = if programme.start_time <= now && programme.end() >= now {
            " ▶"
        } else {
            ""
        };
        lines.push(format!(
            "  #{} {}{}{new}{live} | {} → {}",
            programme.id,
            programme.title,
            episode_code(programme.season, programme.episode),
            wall(programme.start_time, false),
            wall(programme.end(), true)
        ));
    }
    lines.push(String::new());
    lines.push(RECORD_HINT.into());
    Ok(lines.join("\n"))
}

/// `listDvrSettings()`.
async fn list_settings(user_id: i64) -> laravel::Result<String> {
    let settings = DvrSetting::query()
        .filter(DvrSetting::user_id.eq(user_id))
        .get()
        .await?;
    if settings.is_empty() {
        return Ok("No DVR settings found. Please create a DVR setting first.".into());
    }
    let owners = owner_names(settings.iter().map(|setting| setting.id).collect()).await?;
    let mut lines = vec!["Available DVR settings:".to_owned(), String::new()];
    for setting in &settings {
        let name = owners
            .get(&setting.id)
            .cloned()
            .unwrap_or_else(|| format!("DVR Setting #{}", setting.id));
        lines.push(format!("  #{} {name}", setting.id));
    }
    lines.push(String::new());
    lines.push("Pick one and call again with dvr_setting_id.".into());
    Ok(lines.join("\n"))
}

/// The user's DVR setting the call names, as Browse Shows' search over it, or the reply.
async fn browse(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<Result<Browse, String>> {
    let Some(setting_id) = positive(arguments, "dvr_setting_id") else {
        return Ok(Err(list_settings(user_id).await?));
    };
    let browse = Browse::new(user_id, Some(setting_id), timezone.clone()).await?;
    if browse.setting.is_none() {
        return Ok(Err(format!(
            "DVR setting #{setting_id} not found or does not belong to you."
        )));
    }
    Ok(Ok(browse))
}

const DISABLED_HINT: &str =
    "Enable the channel or enable \"Show Disabled Channels in Browse Shows\" in your DVR settings to proceed.";

/// `scheduleOnce()` and `remind()`: a Once rule for an upcoming programme.
async fn record_once(arguments: &Value, user_id: i64, timezone: &TimeZone, remind: bool) -> laravel::Result<String> {
    let Some(programme_id) = positive(arguments, "programme_id") else {
        return Ok(if remind {
            "Missing required parameter: programme_id (required for remind action). Use search or channel_schedule first to find a programme ID.".into()
        } else {
            "Missing required parameter: programme_id (required for schedule_once action).".into()
        });
    };
    let browse = match browse(arguments, user_id, timezone).await? {
        Ok(browse) => browse,
        Err(reply) => return Ok(reply),
    };
    let Some(programme) = browse.owned_programme(programme_id).await? else {
        return Ok(format!("Programme #{programme_id} not found."));
    };
    let at = wall(programme.start_time, false);
    if programme.start_time <= app_time::now(timezone) {
        return Ok(if remind {
            format!("Programme #{programme_id} has already started or finished. Cannot remind for past programmes.")
        } else {
            format!(
                "Programme #{programme_id} has already started or finished. Cannot schedule a once recording for past programmes."
            )
        });
    }
    let channel = browse.channel_for_programme(&programme).await?;
    if !remind
        && let Some((channel_id, label)) = &channel
        && !browse
            .setting
            .as_ref()
            .is_some_and(|setting| setting.include_disabled_channels)
        && !db::table("channels")
            .filter(col("id").eq(*channel_id))
            .value::<bool>("enabled")
            .await?
            .unwrap_or(true)
    {
        let title = label.clone().unwrap_or_else(|| format!("#{channel_id}"));
        return Ok(format!(
            "Channel '{title}' is disabled and your DVR setting excludes disabled channels. {DISABLED_HINT}"
        ));
    }
    match browse.record_once(programme_id).await? {
        Recorded::Created(title) if remind => {
            let channel = match &channel {
                Some((id, _)) => channel_names(vec![*id]).await?.remove(id),
                None => None,
            };
            Ok(format!(
                "Reminder set for '{title}' on {} at {at}. You'll be able to watch or record it when it airs.",
                channel.as_deref().unwrap_or("Unknown channel")
            ))
        }
        Recorded::Created(title) => Ok(format!("Once rule created for '{title}' scheduled at {at}.")),
        Recorded::Exists(title) if remind => {
            Ok(format!("A reminder for '{title}' already exists (scheduled at {at})."))
        }
        Recorded::Exists(_) => Ok("A Once rule for this programme already exists.".into()),
        Recorded::NotFound | Recorded::NoSetting => Ok(format!("Programme #{programme_id} not found.")),
    }
}

async fn schedule_series(arguments: &Value, user_id: i64, timezone: &TimeZone) -> laravel::Result<String> {
    let Some(title) = string(arguments, "title") else {
        return Ok("Missing required parameter: title (required for schedule_series action).".into());
    };
    let browse = match browse(arguments, user_id, timezone).await? {
        Ok(browse) => browse,
        Err(reply) => return Ok(reply),
    };
    let setting = browse
        .setting
        .as_ref()
        .map(|setting| (setting.id, setting.include_disabled_channels));
    let Some((setting_id, include_disabled)) = setting else {
        return list_settings(user_id).await;
    };
    // Faithful to the tool's own check: an exact title, rather than Browse Shows' normalized one
    let exists = DvrRecordingRule::query()
        .filter(DvrRecordingRule::user_id.eq(user_id))
        .filter(DvrRecordingRule::dvr_setting_id.eq(setting_id))
        .filter(DvrRecordingRule::r#type.eq("series"))
        .filter(DvrRecordingRule::series_title.eq(title.as_str()))
        .exists()
        .await?;
    if exists {
        return Ok(format!("A Series rule for '{title}' already exists."));
    }
    let mode = match string(arguments, "series_mode")
        .map(|mode| mode.to_lowercase())
        .as_deref()
    {
        Some("new_only") => "new_flag",
        Some("unique_se") => "unique_se",
        _ => "all",
    };
    let channel_id = positive(arguments, "channel_id");
    if let Some(channel_id) = channel_id {
        let owned = match &browse.owner {
            Some(owner) => Some(
                crate::playlist::output::channels::related(owner)
                    .await?
                    .select(["channels.id"]),
            ),
            None => None,
        };
        let enabled = match owned {
            Some(owned) => {
                db::table("channels")
                    .filter(col("id").eq(channel_id) & col("user_id").eq(user_id) & col("id").is_in(owned))
                    .value::<bool>("enabled")
                    .await?
            }
            None => None,
        };
        let Some(enabled) = enabled else {
            return Ok(format!(
                "Channel #{channel_id} not found, does not belong to you, or is not in the DVR setting's playlist."
            ));
        };
        if !enabled && !include_disabled {
            return Ok(format!(
                "Channel #{channel_id} is disabled and your DVR setting excludes disabled channels. {DISABLED_HINT}"
            ));
        }
    }
    browse
        .record_series(
            &title,
            SeriesOptions {
                series_mode: mode.to_owned(),
                channel_id,
                priority: 50,
                ..SeriesOptions::default()
            },
        )
        .await?;
    let label = crate::models::DVR_SERIES_MODES
        .iter()
        .find(|(value, _)| *value == mode)
        .map_or(mode.to_owned(), |(_, label)| lang::get!(label));
    let pinned = match channel_id {
        Some(id) => format!(" pinned to channel #{id}"),
        None => " (any channel)".to_owned(),
    };
    Ok(format!("Series rule created for '{title}' ({label}){pinned}."))
}

async fn delete_rule(arguments: &Value, user_id: i64) -> laravel::Result<String> {
    let Some(rule_id) = positive(arguments, "rule_id") else {
        return Ok("Missing required parameter: rule_id (required for delete_rule action).".into());
    };
    let Some(rule) = DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule_id) & DvrRecordingRule::user_id.eq(user_id))
        .first()
        .await?
    else {
        return Ok(format!(
            "Recording rule #{rule_id} not found or does not belong to you."
        ));
    };
    let title = rule.series_title.clone().unwrap_or_else(|| format!("Rule #{rule_id}"));
    crate::dvr::actions::delete_rule(rule_id).await?;
    crate::jobs::DvrSchedulerTick::queue().await?;
    Ok(format!("Recording rule '{title}' (ID: {rule_id}) has been deleted."))
}
