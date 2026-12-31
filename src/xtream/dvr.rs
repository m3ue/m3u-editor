//! The DVR actions behind the capability gate (`get_dvr_recordings`, `get_dvr_recording`,
//! `get_dvr_storage`, `list_dvr_series_rules`, `search_epg_shows`): a login's recordings,
//! storage against its quota, series rules, and the guide's shows to record.

use std::collections::HashMap;

use laravel::db::{self, Builder, Condition, Selection, Values, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::{Context, Reply, features};
use crate::dvr::actions::{self, Clock, Target};
use crate::models::{DvrRecording, DvrRecordingRule, DvrSetting, EpgProgramme};
use crate::playlist::output::Playlist;
use crate::playlist::output::channels;
use crate::support::{app_time, json as php, numbers, pcre::Pattern, php_url};

/// The actions this module serves (`DVR_ACTIONS`).
pub const ACTIONS: [&str; 11] = [
    "get_dvr_recordings",
    "get_dvr_recording",
    "get_dvr_storage",
    "list_dvr_series_rules",
    "search_epg_shows",
    "update_dvr_series_rule",
    "delete_dvr_series_rule",
    "create_dvr_series_rule",
    "schedule_dvr",
    "cancel_dvr_recording",
    "delete_dvr_recording",
];

/// `MAX_RECENT_EPISODES`.
const MAX_RECENT_EPISODES: usize = 40;

/// The DVR branch of `handle()`: the capability gate, then the action.
pub async fn handle(context: &Context, action: &str) -> laravel::Result<Reply> {
    let playlist = features::effective_playlist(&context.login.playlist).await?;
    if !features::dvr_granted(playlist.as_ref(), &context.login).await? {
        return Ok(Reply::error(403, "DVR access denied"));
    }
    let Some(playlist) = playlist else {
        return Ok(Reply::error(403, "DVR access denied"));
    };
    let setting_ids = features::dvr_setting_ids(&playlist).await?;
    Ok(match action {
        "get_dvr_recordings" => recordings(context, &setting_ids).await?,
        "get_dvr_recording" => recording(context, &setting_ids).await?,
        "get_dvr_storage" => storage(context, &setting_ids).await?,
        "list_dvr_series_rules" => series_rules(context, &setting_ids).await?,
        "update_dvr_series_rule" => update_series_rule(context, &playlist, &setting_ids).await?,
        "delete_dvr_series_rule" => delete_series_rule(context, &setting_ids).await?,
        "create_dvr_series_rule" => create_series_rule(context, &playlist).await?,
        "schedule_dvr" => schedule(context, &playlist).await?,
        "cancel_dvr_recording" => cancel_recording(context, &setting_ids).await?,
        "delete_dvr_recording" => delete_recording(context, &setting_ids).await?,
        _ => search_epg_shows(context, &playlist, &setting_ids).await?,
    })
}

/// The login's Playlist Auth id, which scopes every DVR query for a guest.
fn auth_id(context: &Context) -> Option<i64> {
    context.login.playlist_auth.as_ref().map(|auth| auth.id)
}

/// The recordings or rules the login may reach (`features::recording_scope()`).
async fn login_scope(context: &Context, table: &str) -> laravel::Result<Option<Condition>> {
    features::recording_scope(&context.login.playlist, auth_id(context), table).await
}

/// The playlist whose channels the login may record: the limited one it came through, else the
/// playlist behind it.
fn recordable<'a>(context: &'a Context, playlist: &'a Playlist) -> &'a Playlist {
    features::limited_playlist(&context.login.playlist).unwrap_or(playlist)
}

/// The refusal of a series rule on any channel from a limited playlist's own login, on a DVR
/// setting that records other channels too. The scheduler limits a guest's rule to the channels
/// they're served; any other login leaves nothing on the rule to limit it by.
async fn needs_channel(context: &Context, channel_id: Option<i64>, setting_id: i64) -> laravel::Result<Option<Reply>> {
    if channel_id.is_some() || auth_id(context).is_some() {
        return Ok(None);
    }
    let Some(limited) = features::limited_playlist(&context.login.playlist) else {
        return Ok(None);
    };
    let covered = features::own_dvr_setting_id(limited).await? == Some(setting_id);
    Ok((!covered).then(|| {
        Reply::error(
            422,
            "Choose a channel: this login can only record the channels it is given",
        )
    }))
}

/// An instant as `toIso8601String()` in the app's timezone.
fn iso(at: Option<Timestamp>, context: &Context) -> Value {
    at.map_or(Value::Null, |at| json!(iso_at(at, context)))
}

fn iso_at(at: Timestamp, context: &Context) -> String {
    at.to_zoned_datetime(context.timezone.clone())
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

/// A `timestamp without time zone` column (a `datetime` cast: the app timezone's wall clock).
fn iso_wall(at: Option<Timestamp>, context: &Context) -> Value {
    iso(at.map(|at| app_time::from_wall_clock(at, &context.timezone)), context)
}

/// `dvrImageUrl()`: stored URLs as they are, relative paths off the Xtream base URL.
fn image_url(path: Option<String>, base_url: &str) -> Value {
    match path.filter(|path| !crate::support::strings::falsy(path)) {
        None => Value::Null,
        Some(path) if php_url::is_valid(&path) => json!(path),
        Some(path) => json!(format!("{base_url}/{}", path.trim_start_matches('/'))),
    }
}

/// What `formatDvrRecording()` reads: the recording with its channel (and EPG channel), DVR
/// setting, rule and the library items made from it.
#[derive(db::FromRow)]
struct RecordingRow {
    id: i64,
    uuid: Option<laravel::str::Uuid>,
    title: Option<String>,
    subtitle: Option<String>,
    status: String,
    channel_id: Option<i64>,
    season: Option<i16>,
    episode: Option<i16>,
    scheduled_start: Option<Timestamp>,
    scheduled_end: Option<Timestamp>,
    actual_start: Option<Timestamp>,
    actual_end: Option<Timestamp>,
    duration_seconds: Option<i32>,
    file_size_bytes: Option<i64>,
    file_path: Option<String>,
    proxy_network_id: Option<String>,
    metadata: Option<Value>,
    epg_programme_data: Option<Value>,
    error_message: Option<String>,
    channel_found: Option<i64>,
    channel_title: Option<String>,
    channel_name: Option<String>,
    channel_logo: Option<String>,
    epg_icon_custom: Option<String>,
    epg_icon: Option<String>,
    dvr_output_format: Option<String>,
    setting_comskip: Option<bool>,
    rule_comskip: Option<bool>,
    episode_cover: Option<String>,
    vod_logo: Option<String>,
}

/// The recordings with what `RecordingRow` reads.
fn recording_query() -> Builder {
    let episode_cover = db::table("episodes as e")
        .left_join("series as se", col("se.id").eq(col("e.series_id")))
        .select(["se.cover"])
        .filter(col("e.dvr_recording_id").eq(col("r.id")))
        .order_by(col("e.id").asc())
        .limit(1);
    let vod_logo = db::table("channels as vc")
        .select(["vc.logo"])
        .filter(col("vc.dvr_recording_id").eq(col("r.id")) & col("vc.is_aio_failover_clone").eq(false))
        .order_by(col("vc.id").asc())
        .limit(1);
    let mut columns: Vec<Selection> = [
        "id",
        "uuid",
        "title",
        "subtitle",
        "status",
        "channel_id",
        "season",
        "episode",
        "scheduled_start",
        "scheduled_end",
        "actual_start",
        "actual_end",
        "duration_seconds",
        "file_size_bytes",
        "file_path",
        "proxy_network_id",
        "metadata",
        "epg_programme_data",
        "error_message",
    ]
    .into_iter()
    .map(|column| col(format!("r.{column}").as_str()).into())
    .collect();
    columns.extend([
        col("c.id").alias("channel_found"),
        col("c.title").alias("channel_title"),
        col("c.name").alias("channel_name"),
        col("c.logo").alias("channel_logo"),
        col("ec.icon_custom").alias("epg_icon_custom"),
        col("ec.icon").alias("epg_icon"),
        col("setting.dvr_output_format").into(),
        col("setting.enable_comskip").alias("setting_comskip"),
        col("rule.enable_comskip").alias("rule_comskip"),
        db::expr(episode_cover).alias("episode_cover"),
        db::expr(vod_logo).alias("vod_logo"),
    ]);
    db::table("dvr_recordings as r")
        .left_join(
            "channels as c",
            col("c.id").eq(col("r.channel_id")) & col("c.is_aio_failover_clone").eq(false),
        )
        .left_join("epg_channels as ec", col("ec.id").eq(col("c.epg_channel_id")))
        .left_join("dvr_settings as setting", col("setting.id").eq(col("r.dvr_setting_id")))
        .left_join(
            "dvr_recording_rules as rule",
            col("rule.id").eq(col("r.dvr_recording_rule_id")),
        )
        .select(columns)
}

/// `formatDvrRecording()`.
fn format_recording(row: RecordingRow, context: &Context, full: bool) -> Value {
    let status = row.status.as_str();
    let uuid = row.uuid.map(|uuid| uuid.to_string()).unwrap_or_default();
    let is_recording = status == "recording";
    let is_completed = status == "completed";
    let has_live_playlist =
        is_recording || (row.proxy_network_id.is_some() && matches!(status, "recording" | "post_processing"));
    let format = if is_completed {
        let configured = row.dvr_output_format.as_deref().unwrap_or("mp4");
        crate::dvr::recording::Setting::file_format(row.file_path.as_deref(), configured).to_owned()
    } else {
        "mp4".into()
    };
    let base_url = &context.base_url;
    let url = |suffix: &str| super::dvr_fields::recording_url(context, &uuid, suffix);
    let stream_url = is_completed.then(|| url(&format!(".{format}")));
    let live_url = has_live_playlist.then(|| url("/live.m3u8"));
    let runs_comskip = row.rule_comskip.unwrap_or_else(|| row.setting_comskip.unwrap_or(false));
    let edl_url = (is_completed && runs_comskip).then(|| url("/edl"));

    let elapsed = match (has_live_playlist, row.actual_start) {
        (true, Some(start)) => {
            let end = row.actual_end.map_or(context.now.as_second(), |end| end.as_second());
            json!((end - start.as_second()).max(0))
        }
        _ => Value::Null,
    };

    let channel_name = row.channel_found.and(row.channel_title.or(row.channel_name));
    // `getChannelIconAttribute()`: the EPG channel's custom icon, its icon, the channel logo
    let channel_icon = row.channel_found.and_then(|_| {
        [row.epg_icon_custom, row.epg_icon, row.channel_logo]
            .into_iter()
            .flatten()
            .find(|icon| !crate::support::strings::falsy(icon))
    });
    let poster = [row.episode_cover, row.vod_logo]
        .into_iter()
        .flatten()
        .find(|path| !crate::support::strings::falsy(path));

    let mut data = Map::new();
    data.insert("id".into(), json!(row.id));
    data.insert("uuid".into(), json!(uuid));
    data.insert("title".into(), json!(row.title));
    data.insert("subtitle".into(), json!(row.subtitle));
    data.insert("status".into(), json!(status));
    data.insert("channel_name".into(), json!(channel_name));
    data.insert("channel_id".into(), json!(row.channel_id));
    data.insert("channel_icon".into(), image_url(channel_icon, base_url));
    data.insert("poster".into(), image_url(poster, base_url));
    for (column, at) in [
        ("scheduled_start", row.scheduled_start),
        ("scheduled_end", row.scheduled_end),
        ("actual_start", row.actual_start),
        ("actual_end", row.actual_end),
    ] {
        data.insert(column.into(), iso(at, context));
    }
    data.insert("duration_seconds".into(), json!(row.duration_seconds));
    data.insert("elapsed_seconds".into(), elapsed);
    data.insert("file_size_bytes".into(), json!(row.file_size_bytes));
    data.insert("season".into(), json!(row.season));
    data.insert("episode".into(), json!(row.episode));
    data.insert("stream_url".into(), json!(stream_url));
    data.insert("live_url".into(), json!(live_url));
    data.insert("edl_url".into(), json!(edl_url));
    data.insert("has_edl".into(), json!(edl_url.is_some()));
    if full {
        let array = |value: Option<Value>| value.map_or(Value::Null, php::decoded_as_array);
        data.insert("metadata".into(), array(row.metadata));
        data.insert("epg_programme_data".into(), array(row.epg_programme_data));
        data.insert("error_message".into(), json!(row.error_message));
    }
    Value::Object(data)
}

/// `DvrRecordingStatus::tryFrom()`.
fn known_status(status: &str) -> bool {
    matches!(
        status,
        "scheduled" | "recording" | "post_processing" | "completed" | "purged" | "failed" | "cancelled"
    )
}

/// `get_dvr_recordings`.
async fn recordings(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    if setting_ids.is_empty() {
        return Ok(Reply::ok(json!([])));
    }
    let limit = context.input.get("limit").map_or(50, php::int).min(200);
    let offset = context.input.get("offset").map_or(0, php::int).max(0);
    let status = context
        .input
        .get("status")
        .filter(|status| php::truthy(status))
        .map(php::to_string)
        .filter(|status| known_status(status));
    let rows = recording_query()
        .filter(col("r.dvr_setting_id").is_in(setting_ids.to_vec()))
        .when_some(login_scope(context, "r.").await?, |query, scope| query.filter(scope))
        .when_some(status, |query, status| query.filter(col("r.status").eq(status)))
        .order_by(col("r.scheduled_start").desc())
        .order_by(col("r.id").desc())
        // Laravel ignores a negative limit
        .when_some(u64::try_from(limit).ok(), |query, limit| query.limit(limit))
        .when(offset > 0, |query| query.offset(u64::try_from(offset).unwrap_or(0)))
        .get::<RecordingRow>()
        .await?;
    let formatted = rows
        .into_iter()
        .map(|row| format_recording(row, context, false))
        .collect::<Vec<_>>();
    Ok(Reply::ok(Value::Array(formatted)))
}

/// `get_dvr_recording`.
async fn recording(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let uuid = context.input.get("recording_id").filter(|uuid| php::truthy(uuid));
    let Some(uuid) = uuid.map(php::to_string) else {
        return Ok(Reply::error(400, "recording_id parameter is required"));
    };
    if setting_ids.is_empty() {
        return Ok(Reply::error(404, "DVR not configured for this playlist"));
    }
    // The column is a uuid: an id Postgres can't read as one fails the query, as it does
    // the editor's, so the cast stays in the SQL
    let found = recording_query()
        .filter(col("r.dvr_setting_id").is_in(setting_ids.to_vec()))
        .filter(col("r.uuid").eq(db::raw!("cast({uuid} as uuid)")))
        .when_some(login_scope(context, "r.").await?, |query, scope| query.filter(scope))
        .first::<RecordingRow>()
        .await;
    match found {
        Err(_) => Ok(Reply::server_error()),
        Ok(None) => Ok(Reply::error(404, "Recording not found")),
        Ok(Some(row)) => Ok(Reply::ok(format_recording(row, context, true))),
    }
}

/// `scopeCountedForStorage()`'s condition on `dvr_recordings r`: completed recordings with a
/// file still on disk, each file counted once (its largest recording).
fn counted_for_storage() -> Condition {
    let largest = db::table("dvr_recordings as largest")
        .select(["largest.id"])
        .filter(
            col("largest.file_path").eq(col("r.file_path"))
                & col("largest.dvr_setting_id").eq(col("r.dvr_setting_id"))
                & col("largest.status").eq("completed"),
        )
        // The builder has no `coalesce()`, so the size ordering (no bindings) is raw
        .order_by(db::expr(db::raw!("coalesce(largest.file_size_bytes, -1)")).desc())
        .order_by(col("largest.id").desc())
        .limit(1);
    col("r.status").eq("completed")
        & col("r.file_path").is_not_null()
        & col("r.file_missing_since").is_null()
        & col("r.id").eq(largest)
}

/// The bytes the recordings `scope` selects use on disk (`sum('file_size_bytes')`).
pub async fn used_bytes(scope: Condition) -> laravel::Result<i64> {
    let used = db::table("dvr_recordings as r")
        .filter(scope & counted_for_storage())
        .sum::<laravel::numeric::Decimal>("r.file_size_bytes")
        .await?;
    Ok(used.and_then(|used| used.to_i64()).unwrap_or(0))
}

/// The recordings `scope` selects (`count()`).
async fn recording_count(scope: Condition) -> laravel::Result<i64> {
    let count = DvrRecording::query().filter(scope).count().await?;
    Ok(i64::try_from(count).unwrap_or(i64::MAX))
}

/// `round($used / $quota * 100, 1)` capped at 100, as PHP's `min()` and `json_encode()` write it.
fn percent(used: i64, quota: i64) -> Value {
    let percent = numbers::round(used as f64 / quota as f64 * 100.0, 1);
    if percent >= 100.0 {
        return json!(100);
    }
    php::decoded_as_array(json!(percent))
}

/// `get_dvr_storage`: a guest's own usage, or the account's across its DVR settings.
async fn storage(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    if let Some(auth) = context.login.playlist_auth.as_ref() {
        let used = used_bytes(col("r.playlist_auth_id").eq(auth.id)).await?;
        let recording_count = recording_count(col("playlist_auth_id").eq(auth.id)).await?;
        let quota = auth.dvr_storage_quota_gb.map(|gb| i64::from(gb) * 1024_i64.pow(3));
        let percent_used = match quota {
            Some(quota) if quota > 0 => percent(used, quota),
            Some(_) => json!(100),
            None => Value::Null,
        };
        return Ok(Reply::ok(json!({
            "used_bytes": used,
            "quota_bytes": quota,
            "percent_used": percent_used,
            "recording_count": recording_count,
            "scope": "guest",
        })));
    }
    if setting_ids.is_empty() {
        return Ok(Reply::ok(json!({
            "used_bytes": 0,
            "quota_bytes": null,
            "percent_used": null,
            "recording_count": 0,
            "scope": "account",
        })));
    }
    let used = used_bytes(col("r.dvr_setting_id").is_in(setting_ids.to_vec())).await?;
    let quotas: Vec<Option<i32>> = DvrSetting::query()
        .filter(DvrSetting::id.is_in(setting_ids.to_vec()))
        .pluck(DvrSetting::global_disk_quota_gb)
        .await?;
    let quota = if quotas.iter().any(|quota| !quota.is_some_and(|gb| gb > 0)) {
        None
    } else {
        Some(
            quotas
                .iter()
                .flatten()
                .map(|gb| i64::from(*gb) * 1024_i64.pow(3))
                .sum::<i64>(),
        )
    };
    let filed = col("dvr_setting_id").is_in(setting_ids.to_vec());
    let recording_count = recording_count(match login_scope(context, "").await? {
        Some(scope) => filed & scope,
        None => filed,
    })
    .await?;
    Ok(Reply::ok(json!({
        "used_bytes": used,
        "quota_bytes": quota,
        "percent_used": quota.filter(|quota| *quota != 0).map_or(Value::Null, |quota| percent(used, quota)),
        "recording_count": recording_count,
        "scope": "account",
    })))
}

/// A series rule as `list_dvr_series_rules` lists it, with its recording count.
#[derive(db::FromRow)]
struct ListedRule {
    id: i64,
    channel_id: Option<i64>,
    series_title: Option<String>,
    match_mode: Option<String>,
    series_mode: Option<String>,
    keep_last: Option<i16>,
    priority: Option<i16>,
    enabled: Option<bool>,
    enable_comskip: Option<bool>,
    start_early_seconds: Option<i32>,
    end_late_seconds: Option<i32>,
    created_at: Option<Timestamp>,
    updated_at: Option<Timestamp>,
    recordings_count: i64,
}

/// `list_dvr_series_rules`: the enabled series rules, newest first.
async fn series_rules(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    if setting_ids.is_empty() {
        return Ok(Reply::ok(json!([])));
    }
    // The editor's `withCount('recordings')` query, for its row order among rules made at the
    // same time
    let recordings_count = db::table("dvr_recordings")
        .select([col("*").count()])
        .filter(col("dvr_recording_rules.id").eq(col("dvr_recordings.dvr_recording_rule_id")));
    let rows = db::table("dvr_recording_rules")
        .select([
            col("dvr_recording_rules.*").into(),
            db::expr(recordings_count).alias("recordings_count"),
        ] as [Selection; 2])
        .filter(col("dvr_setting_id").is_in(setting_ids.to_vec()))
        .filter(col("type").eq("series") & col("enabled").eq(true))
        .when_some(login_scope(context, "").await?, |query, scope| query.filter(scope))
        .order_by(col("created_at").desc())
        .get::<ListedRule>()
        .await?;
    let channel_ids: Vec<i64> = rows.iter().filter_map(|row| row.channel_id).collect();
    let mut names: HashMap<i64, Option<String>> = HashMap::new();
    if !channel_ids.is_empty() {
        let channels = db::table("channels")
            .select(["id", "title", "name"])
            .filter(col("id").is_in(channel_ids) & col("is_aio_failover_clone").eq(false))
            .get::<(i64, Option<String>, Option<String>)>()
            .await?;
        for (id, title, name) in channels {
            names.insert(id, title.or(name));
        }
    }
    let mut formatted = Vec::new();
    for row in rows {
        formatted.push(json!({
            "id": row.id,
            "channel_id": row.channel_id,
            "channel_name": row.channel_id.and_then(|id| names.get(&id).cloned().flatten()),
            "series_title": row.series_title,
            "match_mode": row.match_mode,
            "series_mode": row.series_mode,
            "keep_last": row.keep_last,
            "priority": row.priority,
            "enabled": row.enabled.unwrap_or(false),
            "enable_comskip": row.enable_comskip.unwrap_or(false),
            "start_early_seconds": row.start_early_seconds,
            "end_late_seconds": row.end_late_seconds,
            "created_at": iso_wall(row.created_at, context),
            "updated_at": iso_wall(row.updated_at, context),
            "recording_count": row.recordings_count,
        }));
    }
    Ok(Reply::ok(Value::Array(formatted)))
}

/// The series rule `rule_id` names, among the login's (`(int) $request->input('rule_id')`),
/// or the error reply.
async fn find_series_rule(context: &Context, setting_ids: &[i64]) -> laravel::Result<Result<DvrRecordingRule, Reply>> {
    let rule_id = context.input.get("rule_id").map_or(0, php::int);
    if rule_id == 0 {
        return Ok(Err(Reply::error(400, "rule_id parameter is required")));
    }
    if setting_ids.is_empty() {
        return Ok(Err(Reply::error(404, "DVR not configured for this playlist")));
    }
    let mut query = DvrRecordingRule::query().filter(
        DvrRecordingRule::dvr_setting_id.is_in(setting_ids.iter().copied())
            & DvrRecordingRule::id.eq(rule_id)
            & DvrRecordingRule::r#type.eq("series"),
    );
    if let Some(scope) = login_scope(context, "").await? {
        query = query.filter(scope);
    }
    Ok(query
        .first()
        .await?
        .ok_or_else(|| Reply::error(404, "Series rule not found")))
}

/// `delete_dvr_series_rule`: the rule goes; its recordings stay, unlinked by the database.
async fn delete_series_rule(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let rule = match find_series_rule(context, setting_ids).await? {
        Ok(rule) => rule,
        Err(reply) => return Ok(reply),
    };
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule.id))
        .delete()
        .await?;
    Ok(Reply::ok(json!({ "success": true })))
}

/// `DvrPaddingFields::clampSeconds()`.
fn clamp_padding(seconds: i64) -> i32 {
    seconds.clamp(-86_400, 86_400) as i32
}

/// `$request->input($key)` when it is neither null nor blank.
fn given<'a>(context: &'a Context, key: &str) -> Option<&'a Value> {
    context
        .input
        .get(key)
        .filter(|value| !value.is_null() && value.as_str() != Some(""))
}

/// `DvrRecordingRule`'s `saving` hook: a series rule's normalized title and series key from
/// its title, and `series_mode` kept in step with the legacy `new_only` flag.
pub fn saving_rule(rule: &mut SavingFields) {
    if rule.kind == "series"
        && rule
            .series_title
            .as_deref()
            .is_some_and(|title| !crate::support::strings::falsy(title))
        && rule.dvr_setting_id != 0
    {
        let title = rule.series_title.clone().unwrap_or_default();
        let normalized = normalize_series_title(&title);
        rule.series_key =
            (!normalized.is_empty()).then(|| format!("setting:{}|title:{normalized}", rule.dvr_setting_id));
        rule.normalized_title = (!crate::support::strings::falsy(&normalized)).then_some(normalized);
    }
    if rule.new_only && rule.series_mode != "new_flag" {
        rule.series_mode = "new_flag".into();
    } else if !rule.new_only && rule.series_mode == "new_flag" {
        rule.series_mode = "all".into();
    }
}

/// The rule attributes the `saving` hook reads and writes.
pub struct SavingFields {
    pub kind: String,
    pub series_title: Option<String>,
    pub dvr_setting_id: i64,
    pub new_only: bool,
    pub series_mode: String,
    pub normalized_title: Option<String>,
    pub series_key: Option<String>,
}

impl SavingFields {
    fn of(rule: &DvrRecordingRule) -> Self {
        Self {
            kind: rule.r#type.clone(),
            series_title: rule.series_title.clone(),
            dvr_setting_id: rule.dvr_setting_id,
            new_only: rule.new_only,
            series_mode: rule.series_mode.clone(),
            normalized_title: rule.normalized_title.clone(),
            series_key: rule.series_key.clone(),
        }
    }
}

/// Whether a playlist channel (through the playlist's channel relation) has this id.
async fn playlist_has_channel(playlist: &Playlist, channel_id: i64) -> laravel::Result<bool> {
    channels::related(playlist)
        .await?
        .filter(col("channels.id").eq(channel_id))
        .exists()
        .await
}

/// `update_dvr_series_rule`: only the fields the request carries change (omit to inherit).
async fn update_series_rule(context: &Context, playlist: &Playlist, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let original = match find_series_rule(context, setting_ids).await? {
        Ok(rule) => rule,
        Err(reply) => return Ok(reply),
    };
    let mut rule = original.clone();
    // `$request->exists('channel_id')`: present at all, a blank value meaning any channel
    if let Some(raw) = context.input.get("channel_id") {
        let channel_id = match raw {
            Value::Null => None,
            Value::String(text) if text.is_empty() => None,
            value => Some(php::int(value)),
        };
        if let Some(reply) = needs_channel(context, channel_id, rule.dvr_setting_id).await? {
            return Ok(reply);
        }
        if let Some(channel_id) = channel_id
            && !playlist_has_channel(recordable(context, playlist), channel_id).await?
        {
            return Ok(Reply::error(404, "Channel not found"));
        }
        rule.channel_id = channel_id;
    }
    let enum_value = |key: &str, cases: &[&str]| -> Option<String> {
        let value = context.input.get(key)?;
        let text = match value {
            Value::Null => String::new(),
            other => php::to_string(other),
        };
        cases.contains(&text.as_str()).then_some(text)
    };
    if let Some(mode) = enum_value("match_mode", &["contains", "exact", "starts_with", "tmdb"]) {
        rule.match_mode = mode;
    }
    if let Some(mode) = enum_value("series_mode", &["all", "new_flag", "unique_se"]) {
        rule.new_only = mode == "new_flag";
        rule.series_mode = mode;
    }
    if let Some(keep_last) = context.input.get("keep_last").filter(|value| php::is_numeric(value)) {
        rule.keep_last = Some(php::int(keep_last) as i16);
    }
    if let Some(priority) = context.input.get("priority").filter(|value| php::is_numeric(value)) {
        rule.priority = php::int(priority).clamp(0, 100) as i16;
    }
    if let Some(seconds) = given(context, "start_early_seconds") {
        rule.start_early_seconds = Some(clamp_padding(php::int(seconds)));
    }
    if let Some(seconds) = given(context, "end_late_seconds") {
        rule.end_late_seconds = Some(clamp_padding(php::int(seconds)));
    }
    let mut saving = SavingFields::of(&rule);
    saving_rule(&mut saving);
    rule.series_mode = saving.series_mode;
    rule.normalized_title = saving.normalized_title;
    rule.series_key = saving.series_key;
    // Eloquent saves only a changed model's dirty columns (and only then touches updated_at), so
    // a concurrent edit of another field isn't written back over (#1925)
    let mut values = Values::new();
    let mut dirty = false;
    macro_rules! dirty {
        ($($field:ident),+) => {$(
            if rule.$field != original.$field {
                values = values.set(stringify!($field), rule.$field.clone());
                dirty = true;
            }
        )+};
    }
    dirty!(
        channel_id,
        match_mode,
        series_mode,
        new_only,
        keep_last,
        priority,
        start_early_seconds,
        end_late_seconds,
        normalized_title,
        series_key
    );
    if dirty {
        DvrRecordingRule::query()
            .filter(DvrRecordingRule::id.eq(rule.id))
            .update_values(values.set("updated_at", app_time::to_second(context.wall_clock())))
            .await?;
    }
    Ok(Reply::ok(json!({ "success": true, "rule_id": rule.id })))
}

/// `DvrAccessScope::settingForWriteOnPlaylist()`: the enabled setting of the channel's own
/// playlist, else the playlist's own setting (enabled or not), else its first enabled one.
async fn setting_for_write(playlist: &Playlist, channel_id: Option<i64>) -> laravel::Result<Option<DvrSetting>> {
    if let Some(channel_id) = channel_id {
        let owner = channels::related(playlist)
            .await?
            .filter(col("channels.id").eq(channel_id))
            .value::<i64>("channels.playlist_id")
            .await?;
        if let Some(owner) = owner
            && let Some(setting) = DvrSetting::query()
                .filter(DvrSetting::playlist_id.eq(owner))
                .first()
                .await?
            && setting.enabled
        {
            return Ok(Some(setting));
        }
    }
    if let Some(own) = features::dvr_setting(playlist).await? {
        return DvrSetting::query().find(own.id).await;
    }
    let ids = features::dvr_setting_ids(playlist).await?;
    if ids.is_empty() {
        return Ok(None);
    }
    DvrSetting::query()
        .filter(DvrSetting::id.is_in(ids) & DvrSetting::enabled.eq(true))
        .first()
        .await
}

/// `(string) $request->input($key, '')` trimmed.
fn trimmed(context: &Context, key: &str) -> String {
    let text = context.input.get(key).map(php::to_string).unwrap_or_default();
    super::validation::php_trim(&text).to_owned()
}

/// A rule `DvrRecordingRule::create()` inserts: the given attributes (the rest take the
/// column defaults), stamped now; the `created` hook then schedules it.
/// `create_dvr_series_rule`: a series rule for a show (any channel when none is given); the
/// optional fields omitted inherit (the column default, or the setting at record time).
async fn create_series_rule(context: &Context, playlist: &Playlist) -> laravel::Result<Reply> {
    let channel_id = match context.input.get("channel_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(value) => Some(php::int(value)),
    };
    let title = trimmed(context, "title");
    if crate::support::strings::falsy(&title) {
        return Ok(Reply::error(400, "title is required"));
    }
    let Some(setting) = setting_for_write(playlist, channel_id)
        .await?
        .filter(|setting| setting.enabled)
    else {
        return Ok(Reply::error(422, "DVR is not enabled for this playlist"));
    };
    let normalized = normalize_series_title(&title);
    let mut duplicate = DvrRecordingRule::query().filter(
        DvrRecordingRule::dvr_setting_id.eq(setting.id)
            & DvrRecordingRule::r#type.eq("series")
            & DvrRecordingRule::normalized_title.eq(normalized.clone()),
    );
    if let Some(scope) = login_scope(context, "").await? {
        duplicate = duplicate.filter(scope);
    }
    if let Some(existing) = duplicate.first().await? {
        return Ok(Reply::status(
            409,
            json!({ "error": "A series rule for this show already exists", "rule_id": existing.id, "duplicate": true }),
        ));
    }
    if let Some(reply) = needs_channel(context, channel_id, setting.id).await? {
        return Ok(reply);
    }
    if let Some(channel_id) = channel_id
        && !playlist_has_channel(recordable(context, playlist), channel_id).await?
    {
        return Ok(Reply::error(404, "Channel not found"));
    }
    let enum_input = |key: &str, default: &str, cases: &[&str]| -> Option<String> {
        let text = match context.input.get(key) {
            None => default.to_owned(),
            Some(Value::Null) => String::new(),
            Some(value) => php::to_string(value),
        };
        cases.contains(&text.as_str()).then_some(text)
    };
    let match_mode = enum_input("match_mode", "contains", &["contains", "exact", "starts_with", "tmdb"])
        .unwrap_or_else(|| "contains".into());
    let default_series_mode = setting.default_series_mode.clone().unwrap_or_else(|| "all".into());
    let series_mode = enum_input("series_mode", &default_series_mode, &["all", "new_flag", "unique_se"])
        .unwrap_or_else(|| "all".into());
    let keep_last = match context.input.get("keep_last").filter(|value| php::is_numeric(value)) {
        Some(value) => Some(php::int(value)),
        None => setting.default_series_keep_last.map(i64::from),
    };
    let mut rule = SavingFields {
        kind: "series".into(),
        series_title: Some(title.clone()),
        dvr_setting_id: setting.id,
        new_only: series_mode == "new_flag",
        series_mode,
        normalized_title: None,
        series_key: None,
    };
    saving_rule(&mut rule);
    let mut attributes = Values::new()
        .set("user_id", setting.user_id)
        .set("dvr_setting_id", setting.id)
        .set("playlist_auth_id", auth_id(context))
        .set("type", "series")
        .set("channel_id", channel_id)
        .set("series_title", title.as_str())
        .set("match_mode", match_mode)
        .set("series_mode", rule.series_mode.as_str())
        .set("new_only", rule.new_only)
        .set("keep_last", keep_last)
        .set("enabled", true);
    if let Some(priority) = context.input.get("priority").filter(|value| php::is_numeric(value)) {
        attributes = attributes.set("priority", php::int(priority).clamp(0, 100));
    }
    if let Some(seconds) = given(context, "start_early_seconds") {
        attributes = attributes.set("start_early_seconds", clamp_padding(php::int(seconds)));
    }
    if let Some(seconds) = given(context, "end_late_seconds") {
        attributes = attributes.set("end_late_seconds", clamp_padding(php::int(seconds)));
    }
    let attributes = attributes
        .set("normalized_title", rule.normalized_title.clone())
        .set("series_key", rule.series_key.clone());
    let created = actions::create_rule(&clock(context), attributes).await?;
    Ok(Reply::ok(json!({ "success": true, "rule_id": created.id })))
}

/// A `schedule_dvr` refusal: the legacy `error` string with a stable `code`.
fn schedule_rejection(code: &str, message: &str) -> Reply {
    Reply::status(422, json!({ "error": message, "code": code }))
}

/// `schedule_dvr`: a manual rule recording one channel for a window (a known guide entry).
async fn schedule(context: &Context, playlist: &Playlist) -> laravel::Result<Reply> {
    let channel_id = context.input.get("channel_id").map_or(0, php::int);
    let title = trimmed(context, "title");
    let start = context.input.get("start_time").filter(|value| php::truthy(value));
    let end = context.input.get("end_time").filter(|value| php::truthy(value));
    let (Some(start), Some(end)) = (start, end) else {
        return Ok(Reply::error(
            400,
            "channel_id, title, start_time, and end_time are required",
        ));
    };
    if channel_id == 0 || crate::support::strings::falsy(&title) {
        return Ok(Reply::error(
            400,
            "channel_id, title, start_time, and end_time are required",
        ));
    }
    let parse = |value: &Value| super::epg::carbon_parse(&php::to_string(value), context.now, &context.timezone);
    let (Some(start), Some(end)) = (parse(start), parse(end)) else {
        return Ok(schedule_rejection(
            "invalid_datetime",
            "start_time and end_time must be ISO 8601 date-times",
        ));
    };
    if end <= start {
        return Ok(schedule_rejection(
            "invalid_time_window",
            "end_time must be after start_time",
        ));
    }
    if end <= context.now {
        return Ok(schedule_rejection(
            "window_in_past",
            "The requested recording window has already ended",
        ));
    }
    if end.as_nanosecond() - start.as_nanosecond() > 86_400 * 1_000_000_000 {
        return Ok(schedule_rejection(
            "duration_too_long",
            "Recordings can be at most 24 hours long",
        ));
    }
    for field in ["start_early_seconds", "end_late_seconds"] {
        // Blank means inherit, as in create_dvr_series_rule
        if let Some(value) = given(context, field) {
            let valid = super::validation::is_integer(value) && (-86_400..=86_400).contains(&php::int(value));
            if !valid {
                return Ok(schedule_rejection(
                    "invalid_padding",
                    &format!("{field} must be a whole number of seconds between -86400 and 86400"),
                ));
            }
        }
    }
    let Some(setting) = setting_for_write(playlist, Some(channel_id))
        .await?
        .filter(|setting| setting.enabled)
    else {
        return Ok(Reply::error(422, "DVR is not enabled for this playlist"));
    };
    if let Some(auth) = context.login.playlist_auth.as_ref()
        && let Some(limit) = auth.dvr_max_concurrent_recordings
    {
        let active = recording_count(
            col("playlist_auth_id").eq(auth.id) & col("status").is_in(["recording", "post_processing"]),
        )
        .await?;
        if active >= i64::from(limit) {
            return Ok(Reply::error(422, "Concurrent recording limit reached"));
        }
    }
    if !playlist_has_channel(recordable(context, playlist), channel_id).await? {
        return Ok(Reply::error(404, "Channel not found"));
    }
    let duplicate = DvrRecordingRule::query()
        .filter(
            DvrRecordingRule::dvr_setting_id.eq(setting.id)
                & DvrRecordingRule::r#type.eq("manual")
                & DvrRecordingRule::enabled.eq(true)
                & DvrRecordingRule::channel_id.eq(channel_id)
                & DvrRecordingRule::manual_start.lt(Clock::utc(end))
                & DvrRecordingRule::manual_end.gt(Clock::utc(start)),
        )
        .when_some(login_scope(context, "").await?, |query, scope| query.filter(scope))
        .value(DvrRecordingRule::id)
        .await?;
    if let Some(id) = duplicate {
        return Ok(Reply::status(
            409,
            json!({ "error": "A recording for this airing already exists", "rule_id": id, "duplicate": true }),
        ));
    }
    // `(int) $request->input($field, $default)`: a field given as null is 0
    // `$request->filled()`: absent, null or blank inherits the setting's default
    let padding = |field: &str, default: i16| match context.input.get(field).filter(|value| php::filled(value)) {
        None => i64::from(default),
        Some(value) => php::int(value),
    };
    let attributes = Values::new()
        .set("user_id", setting.user_id)
        .set("dvr_setting_id", setting.id)
        .set("playlist_auth_id", auth_id(context))
        .set("type", "manual")
        .set("channel_id", channel_id)
        .set("series_title", title.as_str())
        .set("match_mode", "exact")
        .set("manual_start", Clock::utc(start))
        .set("manual_end", Clock::utc(end))
        .set(
            "start_early_seconds",
            clamp_padding(padding("start_early_seconds", setting.default_start_early_seconds)),
        )
        .set(
            "end_late_seconds",
            clamp_padding(padding("end_late_seconds", setting.default_end_late_seconds)),
        )
        .set("enabled", true);
    let rule = actions::create_rule(&clock(context), attributes).await?;
    Ok(Reply::ok(json!({
        "success": true,
        "rule_id": rule.id,
        "message": format!("Recording scheduled: {title}"),
    })))
}

/// The login's recording `recording_id` names, in one of `statuses`, or the error reply.
async fn find_target(
    context: &Context,
    setting_ids: &[i64],
    statuses: &[&str],
    missing: &str,
) -> laravel::Result<Result<Target, Reply>> {
    let uuid = context.input.get("recording_id").filter(|uuid| php::truthy(uuid));
    let Some(uuid) = uuid.map(php::to_string) else {
        return Ok(Err(Reply::error(400, "recording_id parameter is required")));
    };
    if setting_ids.is_empty() {
        return Ok(Err(Reply::error(404, "DVR not configured for this playlist")));
    }
    // `uuid = cast(? as uuid)`: a malformed id fails the query, which the editor answers
    // with a server error
    let found = Target::query()
        .filter(col("dvr_setting_id").is_in(setting_ids.to_vec()))
        .filter(col("uuid").eq(db::raw!("cast({uuid} as uuid)")))
        .when_some(login_scope(context, "").await?, |query, scope| query.filter(scope))
        .filter(col("status").is_in(statuses.to_vec()))
        .first::<Target>()
        .await;
    match found {
        Err(_) => Ok(Err(Reply::server_error())),
        Ok(None) => Ok(Err(Reply::error(404, missing))),
        Ok(Some(target)) => Ok(Ok(target)),
    }
}

/// `cancel_dvr_recording` (`DvrRecorderService::cancel()`): the proxy's broadcast stopped, a
/// once rule removed, then a recording with no footage cancelled outright, or one with
/// footage stopped into post-processing so what was captured is kept.
async fn cancel_recording(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let target = match find_target(
        context,
        setting_ids,
        &["scheduled", "recording"],
        "Recording not found or not cancellable",
    )
    .await?
    {
        Ok(target) => target,
        Err(reply) => return Ok(reply),
    };
    actions::cancel(&clock(context), &target).await?;
    Ok(Reply::ok(json!({ "success": true })))
}

/// `delete_dvr_recording`: a finished (or post-processing) recording's proxy resources
/// released, its rule removed when spent, the row deleted and the deletion broadcast, then
/// its file and the library items made from it deleted.
async fn delete_recording(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let target = match find_target(
        context,
        setting_ids,
        &["completed", "failed", "cancelled", "post_processing"],
        "Recording not found or not deletable",
    )
    .await?
    {
        Ok(target) => target,
        Err(reply) => return Ok(reply),
    };
    actions::delete(&clock(context), &target).await?;
    Ok(Reply::ok(json!({ "success": true })))
}

/// The shared DVR writes' clock.
fn clock(context: &Context) -> actions::Clock<'_> {
    actions::Clock {
        now: context.now,
        timezone: context.timezone.clone(),
        settings: &context.settings,
    }
}

/// `SeriesKey::normalize()`: the show-title form series rules match on.
pub fn normalize_series_title(title: &str) -> String {
    let trimmed = crate::support::strings::trim(title);
    if trimmed.is_empty() {
        return String::new();
    }
    let mut text = trimmed.to_lowercase().replace('&', " and ");
    for (pattern, replacement) in [
        ("/[\\(\\[]\\s*(19|20)\\d{2}\\s*[\\)\\]]\\s*$/u", ""),
        ("/\\s+(us|uk|au|ca|nz)(\\s+(19|20)\\d{2})?\\s*$/u", ""),
        ("/\\s+(19|20)\\d{2}\\s*$/u", ""),
        ("/^(a|an|the)\\s+/u", ""),
        ("/['\u{2019}`\"]/u", ""),
        ("/[^\\p{L}\\p{N}]+/u", " "),
    ] {
        if let Ok(pattern) = Pattern::compile(pattern) {
            text = pattern.replace_all(&text, replacement).unwrap_or(text);
        }
    }
    let collapsed = crate::support::strings::trim(&text).to_owned();
    match Pattern::compile("/\\s+/u") {
        Ok(pattern) => pattern.replace_all(&collapsed, " ").unwrap_or(collapsed),
        Err(_) => collapsed,
    }
}

/// A guide programme `search_epg_shows` read.
struct Programme {
    epg_id: i64,
    channel: String,
    title: String,
    subtitle: Option<String>,
    description: Option<String>,
    start: Timestamp,
    end: Option<Timestamp>,
    season: Option<i16>,
    episode: Option<i16>,
}

impl Programme {
    /// `epgChannelKey()`.
    fn key(&self) -> String {
        format!("{}|{}", self.epg_id, self.channel)
    }
}

/// A programme's playlist channel: its id and name.
type ChannelLookup = HashMap<String, (i64, String)>;

/// A show in the search: its normalized and display titles, airings and channels.
type ShowGroup<'a> = (String, String, Vec<&'a Programme>, Vec<(i64, String)>);

/// `search_epg_shows`: the guide's shows matching the query, grouped by series title, with
/// their channels, airings and whether a series rule records them.
async fn search_epg_shows(context: &Context, playlist: &Playlist, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let query = context.input.get("q").map(php::to_string).unwrap_or_default();
    let query = super::validation::php_trim(&query).to_owned();
    if query.chars().count() < 2 {
        return Ok(Reply::error(400, "q parameter is required (minimum 2 characters)"));
    }
    let enabled = if setting_ids.is_empty() {
        false
    } else {
        DvrSetting::query()
            .filter(DvrSetting::id.is_in(setting_ids.to_vec()) & DvrSetting::enabled.eq(true))
            .exists()
            .await?
    };
    if !enabled {
        return Ok(Reply::error(422, "DVR is not enabled for this playlist"));
    }

    // `pluck('id', 'normalized_title')`: a later rule with the same title wins
    let rules = db::table("dvr_recording_rules")
        .select(["id", "normalized_title"])
        .filter(col("dvr_setting_id").is_in(setting_ids.to_vec()) & col("type").eq("series"))
        .when_some(login_scope(context, "").await?, |query, scope| query.filter(scope))
        .get::<(i64, Option<String>)>()
        .await?;
    let mut rule_titles: HashMap<String, i64> = HashMap::new();
    for (id, title) in rules {
        rule_titles.insert(title.unwrap_or_default(), id);
    }

    let now = context.now;
    // A Carbon binding for a `timestamp` column: its wall clock, to the second
    let wall = |at: Timestamp| {
        app_time::to_second(app_time::wall_clock(at, &context.timezone))
            .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
            .datetime()
    };
    let cutoff = Timestamp::from_second(now.as_second() - 86_400).unwrap_or(now);
    // The editor's query (its row order: no ordering, 500 rows at most)
    let mapped = channels::related(recordable(context, playlist))
        .await?
        .select(["channels.epg_channel_id"])
        .filter(col("channels.epg_channel_id").is_not_null());
    let guide_channel = db::table("epg_channels").filter(
        col("epg_channels.epg_id").eq(col("epg_programmes.epg_id"))
            & col("epg_channels.channel_id").eq(col("epg_programmes.epg_channel_id"))
            & col("epg_channels.id").is_in(mapped),
    );
    let pattern = format!("%{}%", like_literal(&query));
    let rows = EpgProgramme::query()
        .filter(db::exists(guide_channel))
        .filter(col("start_time").ge(wall(cutoff)) | col("end_time").gt(wall(now)))
        // `LOWER()` on both sides, as the editor's `whereRaw()` matches it
        .filter(db::expr(db::raw!("LOWER(title)")).like_case_sensitive(db::raw!("LOWER({pattern})")))
        .limit(500)
        .get()
        .await?;
    let programmes: Vec<Programme> = rows
        .into_iter()
        .map(|row| Programme {
            epg_id: row.epg_id,
            channel: row.epg_channel_id,
            title: row.title,
            subtitle: row.subtitle,
            description: row.description,
            start: app_time::from_wall_clock(row.start_time, &context.timezone),
            end: row.end_time.map(|at| app_time::from_wall_clock(at, &context.timezone)),
            season: row.season,
            episode: row.episode,
        })
        .collect();
    let lookup = channel_lookup(recordable(context, playlist), &programmes).await?;

    // Grouped by series title, in first-seen order
    let mut groups: Vec<ShowGroup> = Vec::new();
    for programme in &programmes {
        let normalized = normalize_series_title(&programme.title);
        if normalized.is_empty() {
            continue;
        }
        let index = match groups.iter().position(|(key, ..)| *key == normalized) {
            Some(index) => index,
            None => {
                groups.push((normalized, programme.title.clone(), Vec::new(), Vec::new()));
                groups.len() - 1
            }
        };
        let group = &mut groups[index];
        group.2.push(programme);
        if let Some((channel_id, channel_name)) = lookup.get(&programme.key()) {
            match group.3.iter_mut().find(|(id, _)| id == channel_id) {
                Some(existing) => existing.1 = channel_name.clone(),
                None => group.3.push((*channel_id, channel_name.clone())),
            }
        }
    }

    let payload = |programme: &Programme| {
        let resolved = lookup.get(&programme.key());
        json!({
            "channel_id": resolved.map(|(id, _)| *id),
            "channel_name": resolved.map(|(_, name)| name.clone()),
            "title": programme.title,
            "subtitle": programme.subtitle,
            "start_time": iso_at(programme.start, context),
            "end_time": programme.end.map(|end| iso_at(end, context)),
            "season": programme.season,
            "episode": programme.episode,
            "description": programme.description,
        })
    };
    let mut results: Vec<Value> = Vec::new();
    for (normalized, display_title, group_programmes, group_channels) in &groups {
        let (mut upcoming, mut past): (Vec<&Programme>, Vec<&Programme>) =
            group_programmes.iter().partition(|programme| programme.start > now);
        upcoming.sort_by_key(|programme| programme.start.as_second());
        past.sort_by_key(|programme| std::cmp::Reverse(programme.start.as_second()));
        let next_airing = upcoming.first().map(|programme| iso_at(programme.start, context));
        let ordered: Vec<&Programme> = upcoming.iter().chain(past.iter()).copied().collect();
        let recent: Vec<Value> = ordered
            .iter()
            .take(MAX_RECENT_EPISODES)
            .map(|programme| payload(programme))
            .collect();
        let mut airing_keys: Vec<String> = Vec::new();
        let mut airing_now = Vec::new();
        for programme in &past {
            if !programme.end.is_some_and(|end| end > now) {
                continue;
            }
            let key = lookup
                .get(&programme.key())
                .map_or_else(|| programme.key(), |(id, _)| id.to_string());
            if !airing_keys.contains(&key) {
                airing_keys.push(key);
                airing_now.push(payload(programme));
            }
        }
        let channels: Vec<Value> = group_channels
            .iter()
            .map(|(id, name)| json!({ "channel_id": id, "channel_name": name }))
            .collect();
        results.push(json!({
            "normalized_title": normalized,
            "display_title": display_title,
            "has_series_rule": rule_titles.contains_key(normalized),
            "series_rule_id": rule_titles.get(normalized),
            "channel_count": channels.len(),
            "channels": channels,
            "episode_count": ordered.len(),
            "next_airing_at": next_airing,
            "airing_now": airing_now,
            "recent_episodes": recent,
        }));
    }
    // Next airing first, then most episodes (a stable sort, as PHP's usort)
    results.sort_by(|a, b| {
        let (a_next, b_next) = (a["next_airing_at"].as_str(), b["next_airing_at"].as_str());
        match (a_next, b_next) {
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(a_next), Some(b_next)) => a_next.cmp(b_next),
            (None, None) => b["episode_count"].as_i64().cmp(&a["episode_count"].as_i64()),
        }
    });
    results.truncate(100);
    Ok(Reply::ok(Value::Array(results)))
}

/// `searchEpgShowsChannelLookup()`: the playlist channel behind each programme's EPG channel,
/// enabled channels first.
async fn channel_lookup(playlist: &Playlist, programmes: &[Programme]) -> laravel::Result<ChannelLookup> {
    let mut lookup = ChannelLookup::new();
    if programmes.is_empty() {
        return Ok(lookup);
    }
    let mut by_epg: Vec<(i64, Vec<String>)> = Vec::new();
    for programme in programmes {
        let index = match by_epg.iter().position(|(epg_id, _)| *epg_id == programme.epg_id) {
            Some(index) => index,
            None => {
                by_epg.push((programme.epg_id, Vec::new()));
                by_epg.len() - 1
            }
        };
        if !by_epg[index].1.contains(&programme.channel) {
            by_epg[index].1.push(programme.channel.clone());
        }
    }
    let pairs = db::any(by_epg.iter().map(|(epg_id, xmltv_ids)| {
        col("epg_channels.epg_id").eq(*epg_id) & col("epg_channels.channel_id").is_in(xmltv_ids.clone())
    }));
    let rows = channels::related(playlist)
        .await?
        .join(
            "epg_channels",
            col("epg_channels.id").eq(col("channels.epg_channel_id")),
        )
        .select([
            col("channels.id").into(),
            col("channels.title").into(),
            col("channels.name").into(),
            col("epg_channels.epg_id").into(),
            col("epg_channels.channel_id").alias("xmltv_id"),
        ] as [Selection; 5])
        .filter(pairs)
        .order_by(col("channels.enabled").desc())
        .order_by(col("channels.id").asc())
        .get::<(i64, Option<String>, Option<String>, i64, Option<String>)>()
        .await?;
    for (id, title, name, epg_id, xmltv_id) in rows {
        let key = format!("{epg_id}|{}", xmltv_id.unwrap_or_default());
        if lookup.contains_key(&key) {
            continue;
        }
        let name = title
            .filter(|title| !crate::support::strings::falsy(title))
            .or(name)
            .unwrap_or_default();
        lookup.insert(key, (id, name));
    }
    Ok(lookup)
}

/// `addcslashes($text, '%_\\')`: the text as a literal LIKE pattern.
fn like_literal(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_wildcards_as_addcslashes_does() {
        assert_eq!(like_literal("100% a_b \\ c"), "100\\% a\\_b \\\\ c");
        assert_eq!(like_literal("plain"), "plain");
    }

    #[test]
    fn normalizes_series_titles_as_series_key_does() {
        for (title, expected) in [
            ("  The News Hour (2019) ", "news hour"),
            ("Cooking & Co", "cooking and co"),
            ("Newsroom US 2019", "newsroom"),
            ("NEWS AT TEN!", "news at ten"),
            ("We're Here [2020]", "were here"),
            ("An Ode", "ode"),
            ("The", "the"),
            ("Show 1999", "show"),
            ("!!!", ""),
            ("", ""),
        ] {
            assert_eq!(normalize_series_title(title), expected, "{title}");
        }
    }
}
