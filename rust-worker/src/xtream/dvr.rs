//! The DVR actions behind the capability gate (`get_dvr_recordings`, `get_dvr_recording`,
//! `get_dvr_storage`, `list_dvr_series_rules`, `search_epg_shows`): a login's recordings,
//! storage against its quota, series rules, and the guide's shows to record.

use std::collections::HashMap;

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::db::sqlx::types::time::OffsetDateTime;
use laravel::model::update;
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::{Context, Reply, features};
use crate::models::{DvrRecordingRule, DvrSetting};
use crate::playlist::output::Playlist;
use crate::playlist::output::channels::{self, Sql};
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

/// A `timestamp with time zone` column as `toIso8601String()` in the app's timezone.
fn iso(row: &PgRow, column: &str, context: &Context) -> laravel::Result<Value> {
    let value: Option<OffsetDateTime> = row.try_get(column)?;
    Ok(value
        .and_then(|at| Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok())
        .map_or(Value::Null, |at| json!(iso_at(at, context))))
}

fn iso_at(at: Timestamp, context: &Context) -> String {
    at.to_zoned_datetime(context.timezone.clone())
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

/// A `timestamp without time zone` column (a `datetime` cast: the app timezone's wall clock).
fn iso_wall(row: &PgRow, column: &str, context: &Context) -> laravel::Result<Value> {
    Ok(channels::wall_clock(row, column)?
        .map(|at| app_time::from_wall_clock(at, &context.timezone))
        .map_or(Value::Null, |at| json!(iso_at(at, context))))
}

/// `dvrImageUrl()`: stored URLs as they are, relative paths off the Xtream base URL.
fn image_url(path: Option<String>, base_url: &str) -> Value {
    match path.filter(|path| !crate::support::strings::falsy(path)) {
        None => Value::Null,
        Some(path) if php_url::is_valid(&path) => json!(path),
        Some(path) => json!(format!("{base_url}/{}", path.trim_start_matches('/'))),
    }
}

/// A JSON column as its `array` cast reads it.
fn json_column(row: &PgRow, column: &str) -> laravel::Result<Value> {
    let text: Option<String> = row.try_get(column)?;
    Ok(text
        .and_then(|text| serde_json::from_str(&text).ok())
        .map_or(Value::Null, php::decoded_as_array))
}

/// What `formatDvrRecording()` reads: the recording with its channel (and EPG channel), DVR
/// setting, rule and the library items made from it.
const RECORDING_COLUMNS: &str = "select r.id, r.uuid::text as uuid, r.title, r.subtitle, r.status, r.channel_id, r.season, r.episode, \
    r.scheduled_start, r.scheduled_end, r.actual_start, r.actual_end, r.duration_seconds, r.file_size_bytes, r.proxy_network_id, \
    r.metadata::text as metadata, r.epg_programme_data::text as epg_programme_data, r.error_message, \
    c.id as channel_found, c.title as channel_title, c.name as channel_name, c.logo as channel_logo, ec.icon_custom as epg_icon_custom, ec.icon as epg_icon, \
    setting.id as setting_found, setting.dvr_output_format, setting.enable_comskip as setting_comskip, rule.enable_comskip as rule_comskip, \
    (select se.cover from episodes e left join series se on se.id = e.series_id where e.dvr_recording_id = r.id order by e.id limit 1) as episode_cover, \
    (select vc.logo from channels vc where vc.dvr_recording_id = r.id and vc.is_aio_failover_clone = false order by vc.id limit 1) as vod_logo \
    from dvr_recordings r \
    left join channels c on c.id = r.channel_id and c.is_aio_failover_clone = false \
    left join epg_channels ec on ec.id = c.epg_channel_id \
    left join dvr_settings setting on setting.id = r.dvr_setting_id \
    left join dvr_recording_rules rule on rule.id = r.dvr_recording_rule_id";

/// `formatDvrRecording()`.
fn format_recording(row: &PgRow, context: &Context, full: bool) -> laravel::Result<Value> {
    let status: String = row.try_get("status")?;
    let uuid: String = row.try_get::<Option<String>, _>("uuid")?.unwrap_or_default();
    let is_recording = status == "recording";
    let is_completed = status == "completed";
    let proxy_network_id: Option<String> = row.try_get("proxy_network_id")?;
    let has_live_playlist =
        is_recording || (proxy_network_id.is_some() && matches!(status.as_str(), "recording" | "post_processing"));
    let format = if is_completed {
        row.try_get::<Option<String>, _>("dvr_output_format")?
            .unwrap_or_else(|| "mp4".into())
    } else {
        "mp4".into()
    };
    let base_url = &context.base_url;
    let url = |suffix: &str| super::dvr_fields::recording_url(context, &uuid, suffix);
    let stream_url = is_completed.then(|| url(&format!(".{format}")));
    let live_url = has_live_playlist.then(|| url("/live.m3u8"));
    let rule_comskip: Option<bool> = row.try_get("rule_comskip")?;
    let setting_comskip: Option<bool> = row.try_get("setting_comskip")?;
    let runs_comskip = rule_comskip.unwrap_or_else(|| setting_comskip.unwrap_or(false));
    let edl_url = (is_completed && runs_comskip).then(|| url("/edl"));

    let actual_start: Option<OffsetDateTime> = row.try_get("actual_start")?;
    let actual_end: Option<OffsetDateTime> = row.try_get("actual_end")?;
    let elapsed = match (has_live_playlist, actual_start) {
        (true, Some(start)) => {
            let end = actual_end.map_or(context.now.as_second(), OffsetDateTime::unix_timestamp);
            json!((end - start.unix_timestamp()).max(0))
        }
        _ => Value::Null,
    };

    let channel_found: Option<i64> = row.try_get("channel_found")?;
    let channel_title: Option<String> = row.try_get("channel_title")?;
    let channel_name = channel_found.and(channel_title.or(row.try_get("channel_name")?));
    // `getChannelIconAttribute()`: the EPG channel's custom icon, its icon, the channel logo
    let channel_icon = channel_found.and_then(|_| {
        let pick = |column: &str| {
            row.try_get::<Option<String>, _>(column)
                .ok()
                .flatten()
                .filter(|icon| !crate::support::strings::falsy(icon))
        };
        pick("epg_icon_custom")
            .or_else(|| pick("epg_icon"))
            .or_else(|| pick("channel_logo"))
    });
    let poster = [
        row.try_get::<Option<String>, _>("episode_cover")?,
        row.try_get("vod_logo")?,
    ]
    .into_iter()
    .flatten()
    .find(|path| !crate::support::strings::falsy(path));

    let int = |column: &str| -> laravel::Result<Value> {
        Ok(row
            .try_get::<Option<i64>, _>(column)?
            .map_or(Value::Null, |value| json!(value)))
    };
    let small = |column: &str| -> laravel::Result<Value> {
        Ok(row
            .try_get::<Option<i16>, _>(column)?
            .map_or(Value::Null, |value| json!(value)))
    };
    let int32 = |column: &str| -> laravel::Result<Value> {
        Ok(row
            .try_get::<Option<i32>, _>(column)?
            .map_or(Value::Null, |value| json!(value)))
    };
    let mut data = Map::new();
    data.insert("id".into(), json!(row.try_get::<i64, _>("id")?));
    data.insert("uuid".into(), json!(uuid));
    data.insert("title".into(), json!(row.try_get::<Option<String>, _>("title")?));
    data.insert("subtitle".into(), json!(row.try_get::<Option<String>, _>("subtitle")?));
    data.insert("status".into(), json!(status));
    data.insert("channel_name".into(), json!(channel_name));
    data.insert("channel_id".into(), int("channel_id")?);
    data.insert("channel_icon".into(), image_url(channel_icon, base_url));
    data.insert("poster".into(), image_url(poster, base_url));
    for column in ["scheduled_start", "scheduled_end", "actual_start", "actual_end"] {
        data.insert(column.into(), iso(row, column, context)?);
    }
    data.insert("duration_seconds".into(), int32("duration_seconds")?);
    data.insert("elapsed_seconds".into(), elapsed);
    data.insert("file_size_bytes".into(), int("file_size_bytes")?);
    data.insert("season".into(), small("season")?);
    data.insert("episode".into(), small("episode")?);
    data.insert("stream_url".into(), json!(stream_url));
    data.insert("live_url".into(), json!(live_url));
    data.insert("edl_url".into(), json!(edl_url));
    data.insert("has_edl".into(), json!(edl_url.is_some()));
    if full {
        data.insert("metadata".into(), json_column(row, "metadata")?);
        data.insert("epg_programme_data".into(), json_column(row, "epg_programme_data")?);
        data.insert(
            "error_message".into(),
            json!(row.try_get::<Option<String>, _>("error_message")?),
        );
    }
    Ok(Value::Object(data))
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
    let mut sql = Sql::default();
    sql.push(RECORDING_COLUMNS).push(" where ");
    sql.in_ints("r.dvr_setting_id", setting_ids);
    if let Some(auth) = auth_id(context) {
        sql.push(" and r.playlist_auth_id = ").int(auth);
    }
    if let Some(status) = context.input.get("status").filter(|status| php::truthy(status)) {
        let status = php::to_string(status);
        if known_status(&status) {
            sql.push(" and r.status = ").text(status);
        }
    }
    sql.push(" order by r.scheduled_start desc, r.id desc");
    // Laravel ignores a negative limit
    if limit >= 0 {
        sql.push(" limit ").int(limit);
    }
    if offset > 0 {
        sql.push(" offset ").int(offset);
    }
    let rows = sql.fetch_all().await?;
    let formatted = rows
        .iter()
        .map(|row| format_recording(row, context, false))
        .collect::<laravel::Result<Vec<_>>>()?;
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
    let mut sql = Sql::default();
    sql.push(RECORDING_COLUMNS).push(" where ");
    sql.in_ints("r.dvr_setting_id", setting_ids);
    // The column is a uuid: an id Postgres can't read as one fails the query, as it does
    // the editor's
    sql.push(" and r.uuid = cast(").text(uuid).push(" as uuid)");
    if let Some(auth) = auth_id(context) {
        sql.push(" and r.playlist_auth_id = ").int(auth);
    }
    sql.push(" limit 1");
    let Ok(rows) = sql.fetch_all().await else {
        return Ok(Reply::server_error());
    };
    let Some(row) = rows.first() else {
        return Ok(Reply::error(404, "Recording not found"));
    };
    Ok(Reply::ok(format_recording(row, context, true)?))
}

/// `scopeCountedForStorage()`'s condition on `dvr_recordings r`: completed recordings with a
/// file still on disk, each file counted once (its largest recording).
const COUNTED_FOR_STORAGE: &str = "r.status = 'completed' and r.file_path is not null and r.file_missing_since is null \
    and r.id = (select largest.id from dvr_recordings as largest where largest.file_path = r.file_path \
    and largest.dvr_setting_id = r.dvr_setting_id and largest.status = 'completed' \
    order by coalesce(largest.file_size_bytes, -1) desc, largest.id desc limit 1)";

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
        let mut sql = Sql::default();
        sql.push("select coalesce(sum(r.file_size_bytes), 0)::bigint as used from dvr_recordings r where r.playlist_auth_id = ")
            .int(auth.id)
            .push(" and ")
            .push(COUNTED_FOR_STORAGE);
        let used: i64 = sql
            .fetch_all()
            .await?
            .first()
            .map_or(Ok(0), |row| row.try_get("used"))?;
        let mut count = Sql::default();
        count
            .push("select count(*) as count from dvr_recordings where playlist_auth_id = ")
            .int(auth.id);
        let recording_count: i64 = count
            .fetch_all()
            .await?
            .first()
            .map_or(Ok(0), |row| row.try_get("count"))?;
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
    let mut sql = Sql::default();
    sql.push("select coalesce(sum(r.file_size_bytes), 0)::bigint as used from dvr_recordings r where ");
    sql.in_ints("r.dvr_setting_id", setting_ids);
    sql.push(" and ").push(COUNTED_FOR_STORAGE);
    let used: i64 = sql
        .fetch_all()
        .await?
        .first()
        .map_or(Ok(0), |row| row.try_get("used"))?;
    let mut quotas = Sql::default();
    quotas.push("select global_disk_quota_gb from dvr_settings where ");
    quotas.in_ints("id", setting_ids);
    let quotas: Vec<Option<i32>> = quotas
        .fetch_all()
        .await?
        .iter()
        .map(|row| row.try_get("global_disk_quota_gb"))
        .collect::<Result<_, _>>()?;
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
    let mut count = Sql::default();
    count.push("select count(*) as count from dvr_recordings where ");
    count.in_ints("dvr_setting_id", setting_ids);
    let recording_count: i64 = count
        .fetch_all()
        .await?
        .first()
        .map_or(Ok(0), |row| row.try_get("count"))?;
    Ok(Reply::ok(json!({
        "used_bytes": used,
        "quota_bytes": quota,
        "percent_used": quota.filter(|quota| *quota != 0).map_or(Value::Null, |quota| percent(used, quota)),
        "recording_count": recording_count,
        "scope": "account",
    })))
}

/// `list_dvr_series_rules`: the enabled series rules, newest first.
async fn series_rules(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    if setting_ids.is_empty() {
        return Ok(Reply::ok(json!([])));
    }
    // The editor's query text, for its row order among rules made at the same time
    let mut sql = Sql::default();
    sql.push("select \"dvr_recording_rules\".*, (select count(*) from \"dvr_recordings\" where \"dvr_recording_rules\".\"id\" = \"dvr_recordings\".\"dvr_recording_rule_id\") as \"recordings_count\" from \"dvr_recording_rules\" where ");
    sql.in_ints("\"dvr_setting_id\"", setting_ids);
    sql.push(" and \"type\" = ")
        .text("series")
        .push(" and \"enabled\" = ")
        .bool(true);
    if let Some(auth) = auth_id(context) {
        sql.push(" and \"playlist_auth_id\" = ").int(auth);
    }
    sql.push(" order by \"created_at\" desc");
    let rows = sql.fetch_all().await?;
    let channel_ids: Vec<i64> = rows
        .iter()
        .filter_map(|row| row.try_get::<Option<i64>, _>("channel_id").ok().flatten())
        .collect();
    let mut names: HashMap<i64, Option<String>> = HashMap::new();
    if !channel_ids.is_empty() {
        let mut channels = Sql::default();
        channels.push("select id, title, name from channels where ");
        channels.in_ints("id", &channel_ids);
        channels.push(" and is_aio_failover_clone = ").bool(false);
        for row in channels.fetch_all().await? {
            let title: Option<String> = row.try_get("title")?;
            names.insert(row.try_get("id")?, title.or(row.try_get("name")?));
        }
    }
    let mut formatted = Vec::new();
    for row in &rows {
        let channel_id: Option<i64> = row.try_get("channel_id")?;
        let small = |column: &str| -> laravel::Result<Value> {
            Ok(row
                .try_get::<Option<i16>, _>(column)?
                .map_or(Value::Null, |value| json!(value)))
        };
        let int32 = |column: &str| -> laravel::Result<Value> {
            Ok(row
                .try_get::<Option<i32>, _>(column)?
                .map_or(Value::Null, |value| json!(value)))
        };
        formatted.push(json!({
            "id": row.try_get::<i64, _>("id")?,
            "channel_id": channel_id,
            "channel_name": channel_id.and_then(|id| names.get(&id).cloned().flatten()),
            "series_title": row.try_get::<Option<String>, _>("series_title")?,
            "match_mode": row.try_get::<Option<String>, _>("match_mode")?,
            "series_mode": row.try_get::<Option<String>, _>("series_mode")?,
            "keep_last": small("keep_last")?,
            "priority": small("priority")?,
            "enabled": row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false),
            "enable_comskip": row.try_get::<Option<bool>, _>("enable_comskip")?.unwrap_or(false),
            "start_early_seconds": int32("start_early_seconds")?,
            "end_late_seconds": int32("end_late_seconds")?,
            "created_at": iso_wall(row, "created_at", context)?,
            "updated_at": iso_wall(row, "updated_at", context)?,
            "recording_count": row.try_get::<i64, _>("recordings_count")?,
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
    if let Some(auth) = auth_id(context) {
        query = query.filter(DvrRecordingRule::playlist_auth_id.eq(auth));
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
    let sql = channels::relation_query(playlist, &|sql: &mut Sql| {
        sql.push(" and \"channels\".\"id\" = ").int(channel_id);
    })
    .await?;
    Ok(!sql.fetch_all().await?.is_empty())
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
        if let Some(channel_id) = channel_id
            && !playlist_has_channel(playlist, channel_id).await?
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
    // Eloquent saves only a changed model (and only then touches updated_at)
    if rule != original {
        update!(DvrRecordingRule::query().filter(DvrRecordingRule::id.eq(rule.id)) {
            channel_id: rule.channel_id,
            match_mode: rule.match_mode.clone(),
            series_mode: rule.series_mode.clone(),
            new_only: rule.new_only,
            keep_last: rule.keep_last,
            priority: rule.priority,
            start_early_seconds: rule.start_early_seconds,
            end_late_seconds: rule.end_late_seconds,
            normalized_title: rule.normalized_title.clone(),
            series_key: rule.series_key.clone(),
            updated_at: Some(app_time::to_second(context.wall_clock())),
        })
        .await?;
    }
    Ok(Reply::ok(json!({ "success": true, "rule_id": rule.id })))
}

/// `DvrAccessScope::settingForWriteOnPlaylist()`: the enabled setting of the channel's own
/// playlist, else the playlist's own setting (enabled or not), else its first enabled one.
async fn setting_for_write(playlist: &Playlist, channel_id: Option<i64>) -> laravel::Result<Option<DvrSetting>> {
    if let Some(channel_id) = channel_id {
        let sql = channels::relation_query(playlist, &|sql: &mut Sql| {
            sql.push(" and \"channels\".\"id\" = ").int(channel_id);
        })
        .await?;
        let rows = sql.fetch_all().await?;
        let owner: Option<i64> = match rows.first() {
            Some(row) => row.try_get("playlist_id")?,
            None => None,
        };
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
async fn create_rule(context: &Context, columns: Vec<(&str, RuleValue)>) -> laravel::Result<DvrRecordingRule> {
    let wall = app_time::to_second(context.wall_clock())
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut sql = Sql::default();
    sql.push("insert into dvr_recording_rules (");
    for (column, _) in &columns {
        sql.push(column).push(", ");
    }
    sql.push("updated_at, created_at) values (");
    for (_, value) in columns {
        match value {
            RuleValue::Int(Some(value)) => {
                sql.int(value);
            }
            RuleValue::Text(Some(value)) => {
                sql.text(value);
            }
            RuleValue::Bool(value) => {
                sql.bool(value);
            }
            RuleValue::Instant(at) => {
                sql.push("cast(")
                    .text(
                        at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
                            .strftime("%Y-%m-%d %H:%M:%S+00:00")
                            .to_string(),
                    )
                    .push(" as timestamptz)");
            }
            RuleValue::Int(None) | RuleValue::Text(None) => {
                sql.push("null");
            }
        }
        sql.push(", ");
    }
    sql.push("cast(")
        .text(wall.clone())
        .push(" as timestamp), cast(")
        .text(wall)
        .push(" as timestamp)) returning id");
    let id: i64 = sql
        .fetch_all()
        .await?
        .first()
        .ok_or_else(|| laravel::Error::msg("the rule insert returned no id"))?
        .try_get("id")?;
    let rule = DvrRecordingRule::query()
        .find(id)
        .await?
        .ok_or_else(|| laravel::Error::msg("the new rule is missing"))?;
    if rule.enabled {
        crate::dvr::scheduler::Scheduler {
            now: context.now,
            timezone: context.timezone.clone(),
            settings: &context.settings,
        }
        .schedule_rule_immediately(&rule)
        .await;
    }
    Ok(rule)
}

/// A column value for `create_rule()`.
enum RuleValue {
    Int(Option<i64>),
    Text(Option<String>),
    Bool(bool),
    Instant(Timestamp),
}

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
    if let Some(auth) = auth_id(context) {
        duplicate = duplicate.filter(DvrRecordingRule::playlist_auth_id.eq(auth));
    }
    if let Some(existing) = duplicate.first().await? {
        return Ok(Reply::status(
            409,
            json!({ "error": "A series rule for this show already exists", "rule_id": existing.id, "duplicate": true }),
        ));
    }
    if let Some(channel_id) = channel_id
        && !playlist_has_channel(playlist, channel_id).await?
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
    let mut columns = vec![
        ("user_id", RuleValue::Int(Some(setting.user_id))),
        ("dvr_setting_id", RuleValue::Int(Some(setting.id))),
        ("playlist_auth_id", RuleValue::Int(auth_id(context))),
        ("type", RuleValue::Text(Some("series".into()))),
        ("channel_id", RuleValue::Int(channel_id)),
        ("series_title", RuleValue::Text(Some(title.clone()))),
        ("match_mode", RuleValue::Text(Some(match_mode))),
        ("series_mode", RuleValue::Text(Some(rule.series_mode.clone()))),
        ("new_only", RuleValue::Bool(rule.new_only)),
        ("keep_last", RuleValue::Int(keep_last)),
        ("enabled", RuleValue::Bool(true)),
    ];
    if let Some(priority) = context.input.get("priority").filter(|value| php::is_numeric(value)) {
        columns.push(("priority", RuleValue::Int(Some(php::int(priority).clamp(0, 100)))));
    }
    if let Some(seconds) = given(context, "start_early_seconds") {
        columns.push((
            "start_early_seconds",
            RuleValue::Int(Some(i64::from(clamp_padding(php::int(seconds))))),
        ));
    }
    if let Some(seconds) = given(context, "end_late_seconds") {
        columns.push((
            "end_late_seconds",
            RuleValue::Int(Some(i64::from(clamp_padding(php::int(seconds))))),
        ));
    }
    columns.push(("normalized_title", RuleValue::Text(rule.normalized_title.clone())));
    columns.push(("series_key", RuleValue::Text(rule.series_key.clone())));
    let created = create_rule(context, columns).await?;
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
        let mut sql = Sql::default();
        sql.push("select count(*) as count from dvr_recordings where playlist_auth_id = ")
            .int(auth.id)
            .push(" and status in ('recording', 'post_processing')");
        let active: i64 = sql
            .fetch_all()
            .await?
            .first()
            .map_or(Ok(0), |row| row.try_get("count"))?;
        if active >= i64::from(limit) {
            return Ok(Reply::error(422, "Concurrent recording limit reached"));
        }
    }
    if !playlist_has_channel(playlist, channel_id).await? {
        return Ok(Reply::error(404, "Channel not found"));
    }
    let utc = |at: Timestamp| {
        at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S+00:00")
            .to_string()
    };
    let mut duplicate = Sql::default();
    duplicate
        .push("select id from dvr_recording_rules where dvr_setting_id = ")
        .int(setting.id)
        .push(" and type = 'manual' and enabled = true and channel_id = ")
        .int(channel_id)
        .push(" and manual_start < cast(")
        .text(utc(end))
        .push(" as timestamptz) and manual_end > cast(")
        .text(utc(start))
        .push(" as timestamptz)");
    if let Some(auth) = auth_id(context) {
        duplicate.push(" and playlist_auth_id = ").int(auth);
    }
    duplicate.push(" limit 1");
    if let Some(row) = duplicate.fetch_all().await?.first() {
        let id: i64 = row.try_get("id")?;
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
    let columns = vec![
        ("user_id", RuleValue::Int(Some(setting.user_id))),
        ("dvr_setting_id", RuleValue::Int(Some(setting.id))),
        ("playlist_auth_id", RuleValue::Int(auth_id(context))),
        ("type", RuleValue::Text(Some("manual".into()))),
        ("channel_id", RuleValue::Int(Some(channel_id))),
        ("series_title", RuleValue::Text(Some(title.clone()))),
        ("match_mode", RuleValue::Text(Some("exact".into()))),
        ("manual_start", RuleValue::Instant(start)),
        ("manual_end", RuleValue::Instant(end)),
        (
            "start_early_seconds",
            RuleValue::Int(Some(i64::from(clamp_padding(padding(
                "start_early_seconds",
                setting.default_start_early_seconds,
            ))))),
        ),
        (
            "end_late_seconds",
            RuleValue::Int(Some(i64::from(clamp_padding(padding(
                "end_late_seconds",
                setting.default_end_late_seconds,
            ))))),
        ),
        ("enabled", RuleValue::Bool(true)),
    ];
    let rule = create_rule(context, columns).await?;
    Ok(Reply::ok(json!({
        "success": true,
        "rule_id": rule.id,
        "message": format!("Recording scheduled: {title}"),
    })))
}

/// A recording a cancel or delete acts on.
struct Target {
    id: i64,
    dvr_setting_id: i64,
    file_path: Option<String>,
    proxy_network_id: Option<String>,
    rule_id: Option<i64>,
}

/// The login's recording `recording_id` names, in one of `statuses`, or the error reply.
async fn find_target(
    context: &Context,
    setting_ids: &[i64],
    statuses: &str,
    missing: &str,
) -> laravel::Result<Result<Target, Reply>> {
    let uuid = context.input.get("recording_id").filter(|uuid| php::truthy(uuid));
    let Some(uuid) = uuid.map(php::to_string) else {
        return Ok(Err(Reply::error(400, "recording_id parameter is required")));
    };
    if setting_ids.is_empty() {
        return Ok(Err(Reply::error(404, "DVR not configured for this playlist")));
    }
    let mut sql = Sql::default();
    sql.push(
        "select id, dvr_setting_id, file_path, proxy_network_id, dvr_recording_rule_id from dvr_recordings where ",
    );
    sql.in_ints("dvr_setting_id", setting_ids);
    sql.push(" and uuid = cast(").text(uuid).push(" as uuid)");
    if let Some(auth) = auth_id(context) {
        sql.push(" and playlist_auth_id = ").int(auth);
    }
    sql.push(" and status in ").push(statuses).push(" limit 1");
    let Ok(rows) = sql.fetch_all().await else {
        return Ok(Err(Reply::server_error()));
    };
    let Some(row) = rows.first() else {
        return Ok(Err(Reply::error(404, missing)));
    };
    Ok(Ok(Target {
        id: row.try_get("id")?,
        dvr_setting_id: row.try_get("dvr_setting_id")?,
        file_path: row.try_get("file_path")?,
        proxy_network_id: row.try_get("proxy_network_id")?,
        rule_id: row.try_get("dvr_recording_rule_id")?,
    }))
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

async fn delete_rule(rule_id: i64) -> laravel::Result<()> {
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule_id))
        .delete()
        .await?;
    Ok(())
}

/// `cancel_dvr_recording` (`DvrRecorderService::cancel()`): the proxy's broadcast stopped, a
/// once rule removed, then a recording with no footage cancelled outright, or one with
/// footage stopped into post-processing so what was captured is kept.
async fn cancel_recording(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let target = match find_target(
        context,
        setting_ids,
        "('scheduled', 'recording')",
        "Recording not found or not cancellable",
    )
    .await?
    {
        Ok(target) => target,
        Err(reply) => return Ok(reply),
    };
    let had_footage = target
        .proxy_network_id
        .as_deref()
        .is_some_and(|network| !crate::support::strings::falsy(network));
    if let Some(network) = target.proxy_network_id.as_deref().filter(|_| had_footage) {
        crate::support::proxy::stop_dvr_broadcast(network).await;
    }
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && kind == "once"
    {
        delete_rule(rule_id).await?;
    }
    let utc_now = context
        .now
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S+00:00")
        .to_string();
    let wall = app_time::to_second(context.wall_clock())
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut sql = Sql::default();
    sql.push("update dvr_recordings set ");
    if !had_footage {
        sql.push("status = 'cancelled', proxy_network_id = null, ");
    }
    sql.push("actual_end = cast(")
        .text(utc_now)
        .push(" as timestamptz), error_message = 'Cancelled by user', user_cancelled = true, updated_at = cast(")
        .text(wall.clone())
        .push(" as timestamp) where id = ")
        .int(target.id);
    sql.fetch_all().await?;
    if had_footage {
        // `finalizeStop()`: still recording, so into post-processing
        let mut stop = Sql::default();
        stop.push("update dvr_recordings set status = 'post_processing', updated_at = cast(")
            .text(wall)
            .push(" as timestamp) where id = ")
            .int(target.id)
            .push(" and status not in ('cancelled', 'failed')");
        stop.fetch_all().await?;
    }
    crate::dvr::events::broadcast_status(target.id, None, &context.timezone).await;
    if !had_footage
        && let Some((rule_id, kind)) = rule_type(target.rule_id).await?
        && matches!(kind.as_str(), "once" | "manual")
    {
        // The `updated` hook: a cancelled recording's spent one-shot rule goes
        delete_rule(rule_id).await?;
    }
    crate::support::callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingCancelled@handle",
        json!({ "recording_id": target.id, "post_process": had_footage }),
    )
    .await?;
    Ok(Reply::ok(json!({ "success": true })))
}

/// `delete_dvr_recording`: a finished (or post-processing) recording's proxy resources
/// released, its rule removed when spent, the row deleted and the deletion broadcast; the
/// editor deletes the file and the library items made from it (`DvrRecordingDeleted`).
async fn delete_recording(context: &Context, setting_ids: &[i64]) -> laravel::Result<Reply> {
    let target = match find_target(
        context,
        setting_ids,
        "('completed', 'failed', 'cancelled', 'post_processing')",
        "Recording not found or not deletable",
    )
    .await?
    {
        Ok(target) => target,
        Err(reply) => return Ok(reply),
    };
    if let Some(network) = target
        .proxy_network_id
        .as_deref()
        .filter(|network| !crate::support::strings::falsy(network))
    {
        crate::support::proxy::cleanup_dvr_broadcast(network).await;
    }
    let event = crate::dvr::events::recorded(target.id, &context.timezone).await?;
    // The library items made from the recording (`vodChannel`, `vodEpisode`)
    let linked = |table: &str, clone_scope: bool| {
        let mut sql = Sql::default();
        sql.push("select id from ")
            .push(table)
            .push(" where dvr_recording_id = ")
            .int(target.id);
        if clone_scope {
            sql.push(" and is_aio_failover_clone = false");
        }
        sql.push(" limit 1");
        sql
    };
    let vod_channel: Option<i64> = linked("channels", true)
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?;
    let vod_episode: Option<i64> = linked("episodes", false)
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?;
    if let Some((rule_id, kind)) = rule_type(target.rule_id).await? {
        let mut siblings = Sql::default();
        siblings
            .push("select 1 from dvr_recordings where dvr_recording_rule_id = ")
            .int(rule_id)
            .push(" and id != ")
            .int(target.id)
            .push(" limit 1");
        let has_siblings = !siblings.fetch_all().await?.is_empty();
        if matches!(kind.as_str(), "once" | "manual") || !has_siblings {
            delete_rule(rule_id).await?;
        }
    }
    let mut delete = Sql::default();
    delete.push("delete from dvr_recordings where id = ").int(target.id);
    delete.fetch_all().await?;
    if let Some(event) = event {
        event.send(Some("deleted"), &context.timezone).await;
    }
    crate::support::callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingDeleted@handle",
        json!({
            "recording_id": target.id,
            "dvr_setting_id": target.dvr_setting_id,
            "file_path": target.file_path,
            "vod_channel_id": vod_channel,
            "vod_episode_id": vod_episode,
        }),
    )
    .await?;
    Ok(Reply::ok(json!({ "success": true })))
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
        let mut sql = Sql::default();
        sql.push("select exists(select * from dvr_settings where ");
        sql.in_ints("id", setting_ids);
        sql.push(" and enabled = ").bool(true).push(") as found");
        sql.fetch_all()
            .await?
            .first()
            .map_or(Ok(false), |row| row.try_get("found"))?
    };
    if !enabled {
        return Ok(Reply::error(422, "DVR is not enabled for this playlist"));
    }

    // `pluck('id', 'normalized_title')`: a later rule with the same title wins
    let mut rules = Sql::default();
    rules.push("select \"id\", \"normalized_title\" from \"dvr_recording_rules\" where ");
    rules.in_ints("\"dvr_setting_id\"", setting_ids);
    rules.push(" and \"type\" = ").text("series");
    if let Some(auth) = auth_id(context) {
        rules.push(" and \"playlist_auth_id\" = ").int(auth);
    }
    let mut rule_titles: HashMap<String, i64> = HashMap::new();
    for row in rules.fetch_all().await? {
        let title: Option<String> = row.try_get("normalized_title")?;
        rule_titles.insert(title.unwrap_or_default(), row.try_get("id")?);
    }

    let now = context.now;
    let wall = |at: Timestamp| {
        app_time::wall_clock(at, &context.timezone)
            .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string()
    };
    let cutoff = Timestamp::from_second(now.as_second() - 86_400).unwrap_or(now);
    // The editor's query text (its row order: no ordering, 500 rows at most)
    let mut sql = Sql::default();
    sql.push("select * from \"epg_programmes\" where exists (select 1 from \"epg_channels\" where \"epg_channels\".\"epg_id\" = \"epg_programmes\".\"epg_id\" and \"epg_channels\".\"channel_id\" = \"epg_programmes\".\"epg_channel_id\" and \"epg_channels\".\"id\" in (");
    channels::relation_select(
        playlist,
        "\"channels\".\"epg_channel_id\"",
        "",
        &mut sql,
        &|sql: &mut Sql| {
            sql.push(" and \"channels\".\"epg_channel_id\" is not null");
        },
    )
    .await?;
    sql.push(")) and (\"start_time\" >= ")
        .text(wall(cutoff))
        .push("::timestamp or \"end_time\" > ")
        .text(wall(now))
        .push("::timestamp) and LOWER(title) LIKE LOWER(")
        .text(format!("%{}%", like_literal(&query)))
        .push(") ESCAPE '\\' limit 500");
    let mut programmes = Vec::new();
    for row in sql.fetch_all().await? {
        let local = |column: &str| -> laravel::Result<Option<Timestamp>> {
            Ok(channels::wall_clock(&row, column)?.map(|at| app_time::from_wall_clock(at, &context.timezone)))
        };
        let Some(start) = local("start_time")? else {
            // `$p->start_time->gt()` on a null start: the editor fails
            return Ok(Reply::server_error());
        };
        programmes.push(Programme {
            epg_id: row.try_get("epg_id")?,
            channel: row.try_get::<Option<String>, _>("epg_channel_id")?.unwrap_or_default(),
            title: row.try_get::<Option<String>, _>("title")?.unwrap_or_default(),
            subtitle: row.try_get("subtitle")?,
            description: row.try_get("description")?,
            start,
            end: local("end_time")?,
            season: row.try_get("season")?,
            episode: row.try_get("episode")?,
        });
    }
    let lookup = channel_lookup(playlist, &programmes).await?;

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
    let pairs = |sql: &mut Sql| {
        sql.push(" and (");
        for (index, (epg_id, xmltv_ids)) in by_epg.iter().enumerate() {
            if index > 0 {
                sql.push(" or ");
            }
            sql.push("(\"epg_channels\".\"epg_id\" = ").int(*epg_id).push(" and ");
            sql.in_texts("\"epg_channels\".\"channel_id\"", xmltv_ids);
            sql.push(")");
        }
        sql.push(")");
    };
    let mut sql = Sql::default();
    channels::relation_select(
        playlist,
        "\"channels\".\"id\", \"channels\".\"title\", \"channels\".\"name\", \"epg_channels\".\"epg_id\", \"epg_channels\".\"channel_id\" as \"xmltv_id\"",
        " inner join \"epg_channels\" on \"epg_channels\".\"id\" = \"channels\".\"epg_channel_id\"",
        &mut sql,
        &pairs,
    )
    .await?;
    sql.push(" order by \"channels\".\"enabled\" desc, \"channels\".\"id\" asc");
    for row in sql.fetch_all().await? {
        let epg_id: i64 = row.try_get("epg_id")?;
        let xmltv_id: Option<String> = row.try_get("xmltv_id")?;
        let key = format!("{epg_id}|{}", xmltv_id.unwrap_or_default());
        if lookup.contains_key(&key) {
            continue;
        }
        let title: Option<String> = row.try_get("title")?;
        let name = title
            .filter(|title| !crate::support::strings::falsy(title))
            .or(row.try_get("name")?)
            .unwrap_or_default();
        lookup.insert(key, (row.try_get("id")?, name));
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
