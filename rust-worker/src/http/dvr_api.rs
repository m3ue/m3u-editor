//! `DispatcharrDvrController`: the Dispatcharr-style DVR API at `/recordings` and
//! `/series-rules`, authenticated with a Sanctum API token (`DispatcharrDvrAuthMiddleware`)
//! and scoped to every DVR setting the token's owner has (`DvrAccessScope`).

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::db::sqlx::types::time::OffsetDateTime;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::response::{editor, php_json, redirect};
use super::sanctum::{self, Lookup};
use crate::dvr::actions::{self, Clock, RuleValue, Target};
use crate::dvr::scheduler::Scheduler;
use crate::models::{DvrRecordingRule, DvrSetting};
use crate::playlist::output::channels::{self, Sql};
use crate::playlist::output::{self, Kind};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use crate::xtream::normalize_series_title;

pub(super) fn routes(router: &mut Router) {
    router.get("/recordings", |request: Request| {
        guarded(request, "view", Action::Index)
    });
    router.post("/recordings", |request: Request| {
        guarded(request, "create", Action::Store)
    });
    router.post("/recordings/bulk-delete-upcoming", |request: Request| {
        guarded(request, "delete", Action::BulkDeleteUpcoming)
    });
    router.get("/recordings/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, "view", Action::Show)
    });
    router.delete("/recordings/{id}", |Params(id): Params<String>, request: Request| {
        with_id(request, id, "delete", Action::Destroy)
    });
    for (path, action) in [
        ("stop", Action::Stop as fn(i64) -> Action),
        ("extend", Action::Extend),
        ("update-metadata", Action::UpdateMetadata),
        ("refresh-artwork", Action::RefreshArtwork),
        ("comskip", Action::Comskip),
    ] {
        router.post(
            &format!("/recordings/{{id}}/{path}"),
            move |Params(id): Params<String>, request: Request| with_id(request, id, "update", action),
        );
    }
    router.get(
        "/recordings/{id}/file",
        |Params(id): Params<String>, request: Request| with_id(request, id, "view", Action::File),
    );
    router.get(
        "/recordings/{id}/hls/{*path}",
        |Params((id, path)): Params<(String, String)>, request: Request| async move {
            match record_id(&id) {
                Some(id) => guarded(request, "view", Action::Hls(id, path)).await,
                None => Ok(editor(&request)),
            }
        },
    );
    router.get("/series-rules", |request: Request| {
        guarded(request, "view", Action::SeriesRules)
    });
    router.post("/series-rules", |request: Request| {
        guarded(request, "create", Action::StoreSeriesRule)
    });
    router.delete("/series-rules", |request: Request| {
        guarded(request, "delete", Action::DestroySeriesRule)
    });
    router.post("/series-rules/preview", |request: Request| {
        guarded(request, "view", Action::PreviewSeriesRule)
    });
    router.post("/series-rules/evaluate", |request: Request| {
        guarded(request, "update", Action::EvaluateSeriesRules)
    });
    router.post("/series-rules/bulk-remove", |request: Request| {
        guarded(request, "delete", Action::BulkRemove)
    });
}

/// What a request asks of the controller.
enum Action {
    Index,
    Show(i64),
    Store,
    Destroy(i64),
    Stop(i64),
    Extend(i64),
    UpdateMetadata(i64),
    RefreshArtwork(i64),
    Comskip(i64),
    BulkDeleteUpcoming,
    File(i64),
    Hls(i64, String),
    SeriesRules,
    StoreSeriesRule,
    DestroySeriesRule,
    PreviewSeriesRule,
    EvaluateSeriesRules,
    BulkRemove,
}

/// `whereNumber('id')` then the controller's `int` parameter.
fn record_id(segment: &str) -> Option<i64> {
    (!segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| segment.parse().ok())
        .flatten()
}

async fn with_id(request: Request, id: String, ability: &str, action: fn(i64) -> Action) -> laravel::Result<Response> {
    match record_id(&id) {
        Some(id) => guarded(request, ability, action(id)).await,
        None => Ok(editor(&request)),
    }
}

/// `DvrAccessScope`: the token owner's id and every DVR setting they own.
struct Scope {
    user_id: i64,
    setting_ids: Vec<i64>,
}

/// The request as the controller sees it.
struct Call<'a> {
    request: &'a Request,
    input: crate::http::input::Input,
    scope: Scope,
    settings: GeneralSettings,
    timezone: TimeZone,
    now: Timestamp,
}

impl Call<'_> {
    fn clock(&self) -> Clock<'_> {
        Clock {
            now: self.now,
            timezone: self.timezone.clone(),
            settings: &self.settings,
        }
    }

    fn scheduler(&self) -> Scheduler<'_> {
        Scheduler {
            now: self.now,
            timezone: self.timezone.clone(),
            settings: &self.settings,
        }
    }

    /// An instant as `toIso8601String()` in the app timezone.
    fn iso(&self, at: Timestamp) -> String {
        at.to_zoned_datetime(self.timezone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string()
    }

    /// `trim((string) $request->input($key, ''))`.
    fn trimmed(&self, key: &str) -> String {
        let value = self.input.get(key).map(php::to_string).unwrap_or_default();
        crate::support::strings::trim(&value).to_owned()
    }

    /// `trim((string) $request->query($key, ''))` (an array casts to `Array`).
    fn trimmed_query(&self, key: &str) -> String {
        let query = super::query::Query::from_request(self.request);
        let value = match query.get(key) {
            Some(value) => value.to_owned(),
            None if query.has(key) => "Array".to_owned(),
            None => String::new(),
        };
        crate::support::strings::trim(&value).to_owned()
    }
}

fn detail(status: u16, message: &str) -> Response {
    php_json(status, &json!({ "detail": message }))
}

fn not_found() -> Response {
    detail(404, "Not found.")
}

fn failure(status: u16, error: &str) -> Response {
    php_json(status, &json!({ "success": false, "error": error }))
}

fn error(status: u16, error: &str) -> Response {
    php_json(status, &json!({ "error": error }))
}

fn non_field_error(message: &str) -> Response {
    php_json(400, &json!({ "non_field_errors": [message] }))
}

/// `DispatcharrDvrAuthMiddleware::apiKeyFromRequest()`, then the bearer token, then
/// `?token=`.
fn plain_text_token(request: &Request) -> Option<Value> {
    if let Some(key) = request.header("x-api-key").filter(|key| !key.is_empty()) {
        return Some(Value::from(key));
    }
    let authorization = request.header("authorization").unwrap_or("");
    if authorization.to_ascii_lowercase().starts_with("apikey ") {
        let key = crate::support::strings::trim(&authorization[7..]);
        if !key.is_empty() {
            return Some(Value::from(key));
        }
    }
    if let Some(bearer) = super::dispatcharr::bearer_token(request) {
        return Some(Value::from(bearer));
    }
    super::query::Query::from_request(request).get("token").map(Value::from)
}

/// `DispatcharrDvrAuthMiddleware::handle()`, then the controller action.
async fn guarded(request: Request, ability: &str, action: Action) -> laravel::Result<Response> {
    let token = match plain_text_token(&request) {
        Some(Value::String(token)) if !token.is_empty() => token,
        _ => return Ok(detail(401, "Authentication credentials were not provided.")),
    };
    let token = match sanctum::find_token(&token).await? {
        Lookup::Found(token) => token,
        Lookup::Invalid => return Ok(detail(401, "Invalid token.")),
        Lookup::Error => return Ok(editor(&request)),
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    let wall_clock = app_time::wall_clock(now, &timezone);
    if token.expired(wall_clock) {
        return Ok(detail(401, "Token has expired."));
    }
    let forbidden = || detail(403, "You do not have permission to perform this action.");
    if !token.can(ability) {
        return Ok(forbidden());
    }
    token.touch(wall_clock).await?;

    let user_id = token.user_id;
    let settings_owned = DvrSetting::query()
        .filter(DvrSetting::user_id.eq(user_id))
        .get()
        .await?;
    // `DvrAccessScope::granted()` (`DvrCapabilityGate::granted()` for the owner)
    let granted = crate::xtream::features::dvr_enabled()
        && crate::xtream::features::proxy_integration_enabled()
        && settings_owned.iter().any(|setting| setting.enabled);
    if !granted {
        return Ok(forbidden());
    }
    let call = Call {
        request: &request,
        input: super::xtream::input(&request),
        scope: Scope {
            user_id,
            setting_ids: settings_owned.iter().map(|setting| setting.id).collect(),
        },
        settings,
        timezone,
        now,
    };
    match action {
        Action::Index => index(&call).await,
        Action::Show(id) => show(&call, id).await,
        Action::Store => store(&call).await,
        Action::Destroy(id) => destroy(&call, id).await,
        Action::Stop(id) => stop(&call, id).await,
        Action::Extend(id) => extend(&call, id).await,
        Action::UpdateMetadata(id) => update_metadata(&call, id).await,
        Action::RefreshArtwork(id) => refresh_artwork(&call, id).await,
        Action::Comskip(id) => comskip(&call, id).await,
        Action::BulkDeleteUpcoming => bulk_delete_upcoming(&call).await,
        Action::File(id) => file(&call, id).await,
        Action::Hls(id, path) => hls(&call, id, &path).await,
        Action::SeriesRules => Ok(php_json(200, &json!({ "rules": formatted_series_rules(&call).await? }))),
        Action::StoreSeriesRule => store_series_rule(&call).await,
        Action::DestroySeriesRule => destroy_series_rule(&call).await,
        Action::PreviewSeriesRule => preview_series_rule(&call).await,
        Action::EvaluateSeriesRules => evaluate_series_rules(&call).await,
        Action::BulkRemove => bulk_remove(&call).await,
    }
}

/// `whereIn('dvr_setting_id', $this->dvrSettingIds)` on the given alias.
fn in_scope(sql: &mut Sql, column: &str, scope: &Scope) {
    sql.in_ints(column, &scope.setting_ids);
}

/// What `RecordingResource` reads: the recording, its channel's EPG channel and icons, and
/// the playlists that may own its DVR setting.
const RECORDING_COLUMNS: &str = "select r.id, r.channel_id, r.status, r.user_cancelled, r.title, r.subtitle, r.description, r.season, r.episode, \
    r.scheduled_start, r.scheduled_end, r.programme_start, r.programme_end, r.actual_start, r.actual_end, r.file_path, r.file_size_bytes, \
    r.error_message, r.uuid::text as uuid, r.proxy_network_id, r.metadata::text as metadata, r.epg_programme_data::text as epg_programme_data, \
    c.id as channel_found, c.logo as channel_logo, ec.channel_id as epg_channel_key, ec.icon as epg_icon, ec.icon_custom as epg_icon_custom, \
    s.playlist_id as owner_playlist_id, s.custom_playlist_id as owner_custom_playlist_id, s.merged_playlist_id as owner_merged_playlist_id \
    from dvr_recordings r \
    left join channels c on c.id = r.channel_id and c.is_aio_failover_clone = false \
    left join epg_channels ec on ec.id = c.epg_channel_id \
    left join dvr_settings s on s.id = r.dvr_setting_id";

/// `visibleRecordings()`: the scope's recordings, less cancelled and purged ones.
fn visible_recordings(sql: &mut Sql, scope: &Scope) {
    sql.push(RECORDING_COLUMNS).push(" where ");
    in_scope(sql, "r.dvr_setting_id", scope);
    sql.push(" and r.status not in ('cancelled', 'purged')");
}

async fn find_recording(call: &Call<'_>, id: i64) -> laravel::Result<Option<PgRow>> {
    let mut sql = Sql::default();
    visible_recordings(&mut sql, &call.scope);
    sql.push(" and r.id = ").int(id).push(" limit 1");
    Ok(sql.fetch_all().await?.into_iter().next())
}

/// A `timestamp with time zone` column's instant.
fn instant(row: &PgRow, column: &str) -> laravel::Result<Option<Timestamp>> {
    let value: Option<OffsetDateTime> = row.try_get(column)?;
    Ok(value.and_then(|at| Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok()))
}

/// A JSON column as its `array` cast reads it.
fn json_column(row: &PgRow, column: &str) -> laravel::Result<Value> {
    let text: Option<String> = row.try_get(column)?;
    Ok(text
        .and_then(|text| serde_json::from_str(&text).ok())
        .map_or(Value::Null, php::decoded_as_array))
}

/// An integer column of any width.
fn int_column(row: &PgRow, column: &str) -> laravel::Result<Option<i64>> {
    if let Ok(value) = row.try_get::<Option<i16>, _>(column) {
        return Ok(value.map(i64::from));
    }
    if let Ok(value) = row.try_get::<Option<i32>, _>(column) {
        return Ok(value.map(i64::from));
    }
    Ok(row.try_get::<Option<i64>, _>(column)?)
}

/// PHP's `empty()` on a JSON value.
fn empty(value: Option<&Value>) -> bool {
    value.is_none_or(|value| !php::truthy(value))
}

/// `RecordingResource::dispatcharrStatus()`.
fn dispatcharr_status(status: &str, user_cancelled: bool) -> &'static str {
    match status {
        "scheduled" => "scheduled",
        "recording" | "post_processing" => "recording",
        "completed" | "purged" if user_cancelled => "stopped",
        "completed" | "purged" => "completed",
        "cancelled" => "stopped",
        _ => "interrupted",
    }
}

/// `RecordingResource::filePath()`.
fn file_path(id: i64) -> String {
    format!("/recordings/{id}/file/")
}

/// `RecordingResource::toArray()`.
async fn recording_resource(call: &Call<'_>, row: &PgRow) -> laravel::Result<Value> {
    let id: i64 = row.try_get("id")?;
    let status: String = row.try_get("status")?;
    let user_cancelled: bool = row.try_get::<Option<bool>, _>("user_cancelled")?.unwrap_or(false);
    let programme_data = json_column(row, "epg_programme_data")?;
    let metadata = json_column(row, "metadata")?;
    let path: Option<String> = row.try_get("file_path")?;
    let network: Option<String> = row.try_get("proxy_network_id")?;
    let is_completed = status == "completed";
    let is_live = network.is_some() && matches!(status.as_str(), "recording" | "post_processing");
    let has_file = is_completed && path.as_deref().is_some_and(|path| !path.is_empty() && path != "0");
    let file_url = if is_live {
        Some(format!("/recordings/{id}/hls/index.m3u8"))
    } else if has_file {
        Some(file_path(id))
    } else {
        None
    };
    let iso = |column: &str| -> laravel::Result<Value> {
        Ok(instant(row, column)?.map_or(Value::Null, |at| Value::from(call.iso(at))))
    };
    let scheduled_start = instant(row, "scheduled_start")?;
    let scheduled_end = instant(row, "scheduled_end")?;
    let programme_start = instant(row, "programme_start")?.or(scheduled_start);
    let programme_end = instant(row, "programme_end")?.or(scheduled_end);
    let tvg_id = programme_data
        .get("epg_channel_id")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| {
            row.try_get::<Option<String>, _>("epg_channel_key")
                .ok()
                .flatten()
                .map(Value::from)
        })
        .unwrap_or(Value::Null);
    let season = int_column(row, "season")?;
    let episode = int_column(row, "episode")?;
    Ok(json!({
        "id": id,
        "channel": int_column(row, "channel_id")?,
        "start_time": iso("scheduled_start")?,
        "end_time": iso("scheduled_end")?,
        "task_id": null,
        "custom_properties": {
            "status": dispatcharr_status(&status, user_cancelled),
            "program": {
                "id": null,
                "tvg_id": tvg_id,
                "title": row.try_get::<Option<String>, _>("title")?,
                "sub_title": row.try_get::<Option<String>, _>("subtitle")?,
                "description": row.try_get::<Option<String>, _>("description")?,
                "start_time": programme_start.map(|at| call.iso(at)),
                "end_time": programme_end.map(|at| call.iso(at)),
                "season": season,
                "episode": episode,
            },
            "season": season,
            "episode": episode,
            "rating": programme_data.get("rating").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
            "poster_url": poster_url(call, row, &metadata, &programme_data).await?,
            "file_url": file_url,
            "output_file_url": if is_completed { file_url.clone().map_or(Value::Null, Value::from) } else { Value::Null },
            "file_name": path.as_deref().filter(|path| !path.is_empty() && *path != "0").map(crate::support::php_url::basename),
            "bytes_written": int_column(row, "file_size_bytes")?,
            "started_at": iso("actual_start")?,
            "ended_at": iso("actual_end")?,
            "interrupted_reason": if status == "failed" { row.try_get::<Option<String>, _>("error_message")?.map_or(Value::Null, Value::from) } else { Value::Null },
            "uuid": row.try_get::<Option<String>, _>("uuid")?,
        },
    }))
}

/// `posterUrl()`: the best artwork (TMDB, TVMaze, the programme's icon, the channel's),
/// through the logo proxy when the setting's owning playlist uses it.
async fn poster_url(call: &Call<'_>, row: &PgRow, metadata: &Value, programme_data: &Value) -> laravel::Result<Value> {
    let nested = |source: &str| {
        metadata
            .get(source)
            .and_then(|entry| entry.get("poster_url"))
            .filter(|value| !value.is_null())
            .cloned()
    };
    // `getEpgProgrammeIconAttribute()` and `getChannelIconAttribute()`
    let programme_icon = (!empty(programme_data.get("icon"))).then(|| programme_data["icon"].clone());
    let channel_icon = if row.try_get::<Option<i64>, _>("channel_found")?.is_some() {
        let custom: Option<String> = row.try_get("epg_icon_custom")?;
        let icon: Option<String> = row.try_get("epg_icon")?;
        let logo: Option<String> = row.try_get("channel_logo")?;
        let filled = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty() && text != "0");
        if filled(&custom) {
            custom.map(Value::from)
        } else if filled(&icon) {
            icon.map(Value::from)
        } else {
            logo.filter(|logo| !logo.is_empty() && logo != "0").map(Value::from)
        }
    } else {
        None
    };
    let poster = nested("tmdb")
        .or_else(|| nested("tvmaze"))
        .or(programme_icon)
        .or(channel_icon)
        .unwrap_or(Value::Null);

    let mut owner = None;
    for (kind, column) in [
        (Kind::Standard, "owner_playlist_id"),
        (Kind::Custom, "owner_custom_playlist_id"),
        (Kind::Merged, "owner_merged_playlist_id"),
    ] {
        if let Some(id) = row.try_get::<Option<i64>, _>(column)?
            && let Some(playlist) = output::find(kind, id).await?
        {
            owner = Some(playlist);
            break;
        }
    }
    if !owner.is_some_and(|owner| owner.enable_logo_proxy) {
        return Ok(poster);
    }
    let environment =
        crate::playlist::output::m3u::Environment::new(super::root_url(call.request), call.settings.clone());
    Ok(match poster {
        Value::String(url) => environment
            .proxy_image_url(Some(&url), "poster")
            .map_or(Value::Null, Value::from),
        other => other,
    })
}

/// `index()`: every visible recording by start.
async fn index(call: &Call<'_>) -> laravel::Result<Response> {
    let mut sql = Sql::default();
    visible_recordings(&mut sql, &call.scope);
    sql.push(" order by r.scheduled_start asc");
    let mut recordings = Vec::new();
    for row in sql.fetch_all().await? {
        recordings.push(recording_resource(call, &row).await?);
    }
    Ok(php_json(200, &Value::Array(recordings)))
}

async fn show(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    match find_recording(call, id).await? {
        Some(row) => Ok(php_json(200, &recording_resource(call, &row).await?)),
        None => Ok(not_found()),
    }
}

/// `DvrAccessScope::findChannel()`: one of the owner's channels.
async fn find_channel(call: &Call<'_>, channel_id: i64) -> laravel::Result<Option<PgRow>> {
    let mut sql = Sql::default();
    sql.push("select id, playlist_id, title, title_custom, name from channels where user_id = ")
        .int(call.scope.user_id)
        .push(" and id = ")
        .int(channel_id)
        .push(" and is_aio_failover_clone = false limit 1");
    Ok(sql.fetch_all().await?.into_iter().next())
}

/// `DvrAccessScope::channelIdsForTvgId()`: the owner's channels mapped to this EPG channel
/// id, lowest number first.
async fn channel_ids_for_tvg_id(call: &Call<'_>, tvg_id: &str) -> laravel::Result<Vec<i64>> {
    let mut sql = Sql::default();
    sql.push("select \"channels\".\"id\" from \"channels\" where \"user_id\" = ")
        .int(call.scope.user_id)
        .push(" and exists (select * from \"epg_channels\" where \"channels\".\"epg_channel_id\" = \"epg_channels\".\"id\" and \"channel_id\" = ")
        .text(tvg_id.to_owned())
        .push(") and \"channels\".\"is_aio_failover_clone\" = false order by \"channels\".\"channel\" asc");
    sql.fetch_all()
        .await?
        .iter()
        .map(|row| row.try_get("id").map_err(Into::into))
        .collect()
}

/// `DvrAccessScope::settingForWrite()`: with a channel, the first enabled setting of its own
/// playlist, else one with no playlist whose owner's channels include it; without one, the
/// first enabled setting.
async fn setting_for_write(call: &Call<'_>, channel_id: Option<i64>) -> laravel::Result<Option<DvrSetting>> {
    let mut enabled: Vec<DvrSetting> = DvrSetting::query()
        .filter(DvrSetting::user_id.eq(call.scope.user_id) & DvrSetting::enabled.eq(true))
        .get()
        .await?
        .into_iter()
        .filter(|setting| call.scope.setting_ids.contains(&setting.id))
        .collect();
    enabled.sort_by_key(|setting| setting.id);
    let Some(channel_id) = channel_id else {
        return Ok(enabled.into_iter().next());
    };
    let Some(channel) = find_channel(call, channel_id).await? else {
        return Ok(None);
    };
    let playlist_id: Option<i64> = channel.try_get("playlist_id")?;
    if let Some(setting) = enabled
        .iter()
        .find(|setting| playlist_id.is_some() && setting.playlist_id == playlist_id)
    {
        return Ok(Some(setting.clone()));
    }
    for setting in enabled.into_iter().filter(|setting| setting.playlist_id.is_none()) {
        let mut owner = None;
        for (kind, id) in [
            (Kind::Custom, setting.custom_playlist_id),
            (Kind::Merged, setting.merged_playlist_id),
        ] {
            if let Some(id) = id
                && let Some(playlist) = output::find(kind, id).await?
            {
                owner = Some(playlist);
                break;
            }
        }
        let Some(owner) = owner else {
            continue;
        };
        let sql = channels::relation_query(&owner, &|sql: &mut Sql| {
            sql.push(" and \"channels\".\"id\" = ").int(channel_id);
        })
        .await?;
        if !sql.fetch_all().await?.is_empty() {
            return Ok(Some(setting));
        }
    }
    Ok(None)
}

/// Laravel's `date` rule (and `Carbon::parse()`): the instant of a date string Carbon and
/// `date_parse()` both read. `Err` for a value only the editor can judge (a format the
/// worker doesn't parse).
fn date_value(call: &Call<'_>, value: Option<&Value>) -> Result<Option<Timestamp>, ()> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            match crate::xtream::epg::carbon_parse(text, call.now, &call.timezone) {
                Some(at) => Ok(Some(at)),
                None => Err(()),
            }
        }
        Some(Value::Number(_)) => Err(()),
        _ => Ok(None),
    }
}

/// `validateRequired()`.
fn required(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(_) => true,
    }
}

/// `store()`: a one-off recording as a manual rule, scheduled at once.
async fn store(call: &Call<'_>) -> laravel::Result<Response> {
    let channel = call.input.get("channel");
    let start = call.input.get("start_time");
    let end = call.input.get("end_time");
    let (Ok(start_at), Ok(end_at)) = (date_value(call, start), date_value(call, end)) else {
        return Ok(editor(call.request));
    };
    let mut errors = Map::new();
    let mut fail = |field: &str, message: String| {
        if let Some(messages) = errors
            .entry(field.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
        {
            messages.push(Value::from(message));
        }
    };
    if !required(channel) {
        fail("channel", "The channel field is required.".into());
    } else if !crate::xtream::validation::is_integer(channel.unwrap_or(&Value::Null)) {
        fail("channel", "The channel field must be an integer.".into());
    }
    if !required(start) {
        fail("start_time", "The start time field is required.".into());
    } else if start_at.is_none() {
        fail("start_time", "The start time field must be a valid date.".into());
    }
    if !required(end) {
        fail("end_time", "The end time field is required.".into());
    } else {
        if end_at.is_none() {
            fail("end_time", "The end time field must be a valid date.".into());
        }
        // `after:start_time`, compared to the second
        let after = matches!((start_at, end_at), (Some(start), Some(end)) if end.as_second() > start.as_second());
        if !after {
            fail("end_time", "The end time field must be a date after start time.".into());
        }
    }
    if let Some(properties) = call.input.get("custom_properties")
        && !properties.is_null()
        && !properties.is_array()
        && !properties.is_object()
    {
        fail(
            "custom_properties",
            "The custom properties field must be an array.".into(),
        );
    }
    if !errors.is_empty() {
        return Ok(php_json(400, &Value::Object(errors)));
    }
    let (Some(start_at), Some(end_at)) = (start_at, end_at) else {
        return Ok(editor(call.request));
    };

    let channel_id = php::int(channel.unwrap_or(&Value::Null));
    let Some(channel) = find_channel(call, channel_id).await? else {
        return Ok(php_json(
            400,
            &json!({ "channel": [format!("Invalid pk \"{channel_id}\" - object does not exist.")] }),
        ));
    };
    if end_at < call.now {
        return Ok(non_field_error("End time must be in the future."));
    }
    let Some(setting) = setting_for_write(call, Some(channel_id)).await? else {
        return Ok(non_field_error("DVR is not enabled for this channel."));
    };

    let mut existing = Sql::default();
    existing.push("select id from dvr_recording_rules where ");
    in_scope(&mut existing, "dvr_setting_id", &call.scope);
    existing
        .push(" and dvr_setting_id = ")
        .int(setting.id)
        .push(" and type = 'manual' and enabled = true and channel_id = ")
        .int(channel_id)
        .push(" and manual_start < cast(")
        .text(Clock::utc(end_at))
        .push(" as timestamptz) and manual_end > cast(")
        .text(Clock::utc(start_at))
        .push(" as timestamptz) limit 1");
    if let Some(row) = existing.fetch_all().await?.first() {
        let rule_id: i64 = row.try_get("id")?;
        let mut latest = Sql::default();
        latest
            .push("select id from dvr_recordings where dvr_recording_rule_id = ")
            .int(rule_id)
            .push(" order by id desc limit 1");
        let recording: Option<i64> = latest
            .fetch_all()
            .await?
            .first()
            .map(|row| row.try_get("id"))
            .transpose()?;
        return Ok(php_json(
            409,
            &json!({ "detail": "A recording for this time window already exists.", "id": recording }),
        ));
    }

    let program = call
        .input
        .get("custom_properties")
        .and_then(|properties| properties.get("program"));
    let is_epg_based = program.is_some_and(|program| program.is_array() || program.is_object());
    let program_title = match program {
        Some(program) if is_epg_based => {
            let title = program.get("title").map(php::to_string).unwrap_or_default();
            crate::support::strings::trim(&title).to_owned()
        }
        _ => String::new(),
    };
    let title = if crate::support::strings::falsy(&program_title) {
        let custom: Option<String> = channel.try_get("title_custom")?;
        let plain: Option<String> = channel.try_get("title")?;
        let name: Option<String> = channel.try_get("name")?;
        custom.or(plain).or(name).unwrap_or_default()
    } else {
        program_title
    };
    let padding = |seconds: i16| i64::from(if is_epg_based { seconds } else { 0 });
    let clock = call.clock();
    let rule = actions::create_rule(
        &clock,
        vec![
            ("user_id", RuleValue::Int(Some(setting.user_id))),
            ("dvr_setting_id", RuleValue::Int(Some(setting.id))),
            ("type", RuleValue::Text(Some("manual".into()))),
            ("channel_id", RuleValue::Int(Some(channel_id))),
            ("series_title", RuleValue::Text(Some(title))),
            ("match_mode", RuleValue::Text(Some("exact".into()))),
            ("manual_start", RuleValue::Instant(start_at)),
            ("manual_end", RuleValue::Instant(end_at)),
            (
                "start_early_seconds",
                RuleValue::Int(Some(padding(setting.default_start_early_seconds))),
            ),
            (
                "end_late_seconds",
                RuleValue::Int(Some(padding(setting.default_end_late_seconds))),
            ),
            ("enabled", RuleValue::Bool(true)),
        ],
    )
    .await?;

    let mut sql = Sql::default();
    sql.push(RECORDING_COLUMNS)
        .push(" where r.dvr_recording_rule_id = ")
        .int(rule.id)
        .push(" order by r.id desc limit 1");
    let Some(row) = sql.fetch_all().await?.into_iter().next() else {
        actions::delete_rule(rule.id).await?;
        return Ok(non_field_error(
            "The recording could not be scheduled. It may already be scheduled, or the DVR is at capacity.",
        ));
    };
    Ok(php_json(201, &recording_resource(call, &row).await?))
}

/// `destroy()`: stopped first when scheduled or recording, then deleted with its files.
async fn destroy(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    let status: String = row.try_get("status")?;
    let clock = call.clock();
    if matches!(status.as_str(), "scheduled" | "recording")
        && let Some(target) = Target::find(id).await?
    {
        actions::cancel(&clock, &target).await?;
    }
    if let Some(target) = Target::find(id).await? {
        actions::delete(&clock, &target).await?;
    }
    Ok(Response::new("").with_status(StatusCode::NO_CONTENT))
}

/// `stop()`: a scheduled or running recording stopped, keeping what was captured.
async fn stop(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    let status: String = row.try_get("status")?;
    if !matches!(status.as_str(), "scheduled" | "recording") {
        let user_cancelled = row.try_get::<Option<bool>, _>("user_cancelled")?.unwrap_or(false);
        return Ok(failure(
            409,
            &format!("Recording is already {}", dispatcharr_status(&status, user_cancelled)),
        ));
    }
    if let Some(target) = Target::find(id).await? {
        actions::cancel(&call.clock(), &target).await?;
    }
    Ok(php_json(200, &json!({ "success": true, "status": "stopped" })))
}

/// `extend()`: a recording that hasn't started moved to end later.
async fn extend(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    // `filter_var($value, FILTER_VALIDATE_INT)`
    let extra = call
        .input
        .get("extra_minutes")
        .filter(|value| crate::xtream::validation::is_integer(value))
        .map(php::int);
    let Some(extra) = extra.filter(|minutes| *minutes > 0) else {
        return Ok(failure(400, "extra_minutes must be a positive integer"));
    };
    let status: String = row.try_get("status")?;
    if status == "recording" {
        return Ok(failure(
            409,
            "A recording that is already in progress cannot be extended",
        ));
    }
    if status != "scheduled" {
        return Ok(failure(400, "Recording has already finished"));
    }
    let Some(end) = instant(&row, "scheduled_end")? else {
        return Ok(editor(call.request));
    };
    let new_end = end
        .to_zoned_datetime(call.timezone.clone())
        .checked_add(laravel::time::Span::new().minutes(extra))
        .map_or(end, |at| at.timestamp());
    let mut sql = Sql::default();
    sql.push("update dvr_recordings set scheduled_end = cast(")
        .text(Clock::utc(new_end))
        .push(" as timestamptz), updated_at = cast(")
        .text(call.clock().wall())
        .push(" as timestamp) where id = ")
        .int(id);
    sql.fetch_all().await?;
    Ok(php_json(
        200,
        &json!({ "success": true, "new_end_time": call.iso(new_end) }),
    ))
}

/// The editor's job for a recording (`DvrRecordingJobRequested`).
async fn request_job(job: &str, id: i64) -> laravel::Result<()> {
    crate::support::callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingJobRequested@handle",
        json!({ "job": job, "recording_id": id }),
    )
    .await
}

/// `hasFilePath()`.
fn has_file(row: &PgRow) -> laravel::Result<bool> {
    let status: String = row.try_get("status")?;
    let path: Option<String> = row.try_get("file_path")?;
    Ok(status == "completed" && path.as_deref().is_some_and(|path| !path.is_empty() && path != "0"))
}

/// `updateMetadata()`: a new title and/or description (blanks ignored); a completed recording
/// is integrated into the library again.
async fn update_metadata(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    if call.input.get("title").is_none() && call.input.get("description").is_none() {
        return Ok(failure(400, "No fields to update"));
    }
    let title = call.trimmed("title");
    let description = call.trimmed("description");
    if title.is_empty() && description.is_empty() {
        return Ok(failure(400, "Title and description cannot be blank"));
    }
    let current_title: Option<String> = row.try_get("title")?;
    let current_description: Option<String> = row.try_get("description")?;
    let title_changed = !title.is_empty() && current_title.as_deref() != Some(title.as_str());
    let description_changed = !description.is_empty() && current_description.as_deref() != Some(description.as_str());
    if title_changed || description_changed {
        let mut sql = Sql::default();
        sql.push("update dvr_recordings set ");
        if title_changed {
            sql.push("title = ").text(title).push(", ");
        }
        if description_changed {
            sql.push("description = ").text(description).push(", ");
        }
        sql.push("updated_at = cast(")
            .text(call.clock().wall())
            .push(" as timestamp) where id = ")
            .int(id);
        sql.fetch_all().await?;
    }
    if has_file(&row)? {
        request_job("integrate", id).await?;
    }
    Ok(php_json(200, &json!({ "success": true })))
}

/// `refreshArtwork()`: metadata enrichment queued again for a completed recording.
async fn refresh_artwork(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    if !has_file(&row)? {
        return Ok(failure(400, "Artwork can only be refreshed for a completed recording"));
    }
    let mut sql = Sql::default();
    sql.push("select s.enable_metadata_enrichment from dvr_recordings r join dvr_settings s on s.id = r.dvr_setting_id where r.id = ")
        .int(id);
    let enrichment = sql
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<Option<bool>, _>("enable_metadata_enrichment"))
        .transpose()?
        .flatten()
        .unwrap_or(false);
    if !enrichment {
        return Ok(failure(400, "Metadata enrichment is disabled for this DVR"));
    }
    request_job("enrich", id).await?;
    Ok(php_json(
        200,
        &json!({ "success": true, "message": "Artwork refresh started" }),
    ))
}

/// `comskip()`: commercial detection queued on the recording's file.
async fn comskip(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    if !has_file(&row)? {
        return Ok(failure(400, "Recording file is not available"));
    }
    request_job("comskip", id).await?;
    Ok(php_json(200, &json!({ "success": true, "queued": true })))
}

/// `cancelScheduled()`: every still-scheduled recording the filter selects cancelled, in id
/// order.
async fn cancel_scheduled(call: &Call<'_>, filter: &(dyn Fn(&mut Sql) + Sync)) -> laravel::Result<i64> {
    let mut sql = Sql::default();
    sql.push(
        "select id, dvr_setting_id, file_path, proxy_network_id, dvr_recording_rule_id from dvr_recordings where ",
    );
    in_scope(&mut sql, "dvr_setting_id", &call.scope);
    filter(&mut sql);
    sql.push(" and status = 'scheduled' order by id asc");
    let targets = sql
        .fetch_all()
        .await?
        .iter()
        .map(Target::from_row)
        .collect::<laravel::Result<Vec<_>>>()?;
    let clock = call.clock();
    for target in &targets {
        actions::cancel(&clock, target).await?;
    }
    Ok(targets.len() as i64)
}

/// `bulkDeleteUpcoming()`: every scheduled recording that hasn't started cancelled.
async fn bulk_delete_upcoming(call: &Call<'_>) -> laravel::Result<Response> {
    let now = Clock::utc(call.now);
    let removed = cancel_scheduled(call, &|sql: &mut Sql| {
        sql.push(" and scheduled_start > cast(")
            .text(now.clone())
            .push(" as timestamptz)");
    })
    .await?;
    Ok(php_json(200, &json!({ "success": true, "removed": removed })))
}

/// `file()`: the finished file, or the live playlist while recording.
async fn file(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    if find_recording(call, id).await?.is_none() {
        return Ok(not_found());
    }
    match super::dvr_stream::by_id(id).await? {
        Some(recording) => super::dvr_stream::serve_recording(call.request, &recording).await,
        None => Ok(not_found()),
    }
}

/// `hls()`: the live playlist while recording, the file once finished.
async fn hls(call: &Call<'_>, id: i64, path: &str) -> laravel::Result<Response> {
    let row = find_recording(call, id).await?;
    let (Some(row), true) = (row, path.ends_with(".m3u8")) else {
        return Ok(not_found());
    };
    let Some(recording) = super::dvr_stream::by_id(id).await? else {
        return Ok(not_found());
    };
    let status: String = row.try_get("status")?;
    let network: Option<String> = row.try_get("proxy_network_id")?;
    if network.is_some() && matches!(status.as_str(), "recording" | "post_processing") {
        return super::dvr_stream::serve_live_playlist(call.request, &recording).await;
    }
    if has_file(&row)? {
        // `redirect()->to()`: an absolute URL, the path's trailing slash trimmed before any
        // query is put back
        let query = super::query::Query::from_request(call.request);
        let token = query.get("token").filter(|token| !token.is_empty() && *token != "0");
        let target = match token {
            Some(token) => format!(
                "{}?token={}",
                file_path(id).trim_end_matches('/'),
                crate::support::url::urlencode(token)
            ),
            None => file_path(id).trim_end_matches('/').to_owned(),
        };
        return Ok(redirect(&format!("{}{target}", super::root_url(call.request)), None));
    }
    Ok(not_found())
}

/// `SeriesRuleResource` for the scope's series rules, oldest first.
async fn formatted_series_rules(call: &Call<'_>) -> laravel::Result<Value> {
    let mut sql = Sql::default();
    sql.push(
        "select r.id, r.channel_id, r.series_title, r.series_mode, r.match_mode, r.enabled, ec.channel_id as epg_channel_key \
         from dvr_recording_rules r left join channels c on c.id = r.channel_id and c.is_aio_failover_clone = false \
         left join epg_channels ec on ec.id = c.epg_channel_id where ",
    );
    in_scope(&mut sql, "r.dvr_setting_id", &call.scope);
    sql.push(" and r.type = 'series' order by r.created_at asc");
    let mut rules = Vec::new();
    for row in sql.fetch_all().await? {
        let mut rule = Map::new();
        rule.insert("id".into(), Value::from(row.try_get::<i64, _>("id")?));
        rule.insert(
            "tvg_id".into(),
            Value::from(row.try_get::<Option<String>, _>("epg_channel_key")?.unwrap_or_default()),
        );
        let series_mode: Option<String> = row.try_get("series_mode")?;
        rule.insert(
            "mode".into(),
            Value::from(if series_mode.as_deref() == Some("new_flag") {
                "new"
            } else {
                "all"
            }),
        );
        if let Some(title) = row.try_get::<Option<String>, _>("series_title")? {
            rule.insert("title".into(), Value::from(title));
        }
        let match_mode: Option<String> = row.try_get("match_mode")?;
        rule.insert(
            "title_mode".into(),
            Value::from(if match_mode.as_deref() == Some("exact") {
                "exact"
            } else {
                "contains"
            }),
        );
        rule.insert("description".into(), Value::from(""));
        rule.insert("description_mode".into(), Value::from("contains"));
        if let Some(channel_id) = row.try_get::<Option<i64>, _>("channel_id")? {
            rule.insert("channel_id".into(), Value::from(channel_id));
        }
        rule.insert(
            "enabled".into(),
            Value::from(row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false)),
        );
        rules.push(Value::Object(rule));
    }
    Ok(Value::Array(rules))
}

/// A series rule a request describes (`buildSeriesRule()`), unsaved.
struct SeriesRule {
    setting: DvrSetting,
    channel_id: Option<i64>,
    title: String,
    match_mode: &'static str,
    series_mode: &'static str,
}

/// `buildSeriesRule()`: the payload validated into an unsaved series rule, or the refusal.
async fn build_series_rule(call: &Call<'_>) -> laravel::Result<Result<SeriesRule, Response>> {
    let title = call.trimmed("title");
    let or_default = |key: &str, default: &str| {
        let value = call.input.get(key).filter(|value| php::truthy(value));
        value.map_or_else(|| default.to_owned(), php::to_string).to_lowercase()
    };
    let mode = or_default("mode", "all");
    let title_mode = or_default("title_mode", "exact");
    let tvg_id = call.trimmed("tvg_id");
    if !matches!(mode.as_str(), "all" | "new") {
        return Ok(Err(error(400, "mode must be 'all' or 'new'")));
    }
    if !matches!(title_mode.as_str(), "exact" | "contains" | "search" | "regex") {
        return Ok(Err(error(
            400,
            "title_mode must be one of exact, contains, search, regex",
        )));
    }
    if title_mode == "regex" {
        return Ok(Err(error(400, "regex title matching is not supported")));
    }
    if !call.trimmed("description").is_empty() {
        return Ok(Err(error(400, "Description matching is not supported")));
    }
    if title.is_empty() {
        return Ok(Err(error(400, "A title is required")));
    }
    let mut channel_id = call
        .input
        .filled("channel_id")
        .then(|| php::int(call.input.get("channel_id").unwrap_or(&Value::Null)));
    if let Some(id) = channel_id
        && find_channel(call, id).await?.is_none()
    {
        return Ok(Err(error(400, "channel_id does not exist")));
    }
    if channel_id.is_none() && !tvg_id.is_empty() {
        channel_id = channel_ids_for_tvg_id(call, &tvg_id).await?.first().copied();
        if channel_id.is_none() {
            return Ok(Err(error(400, "No channel is mapped to this tvg_id")));
        }
    }
    let Some(setting) = setting_for_write(call, channel_id).await? else {
        return Ok(Err(error(400, "DVR is not enabled for this playlist")));
    };
    Ok(Ok(SeriesRule {
        setting,
        channel_id,
        title,
        match_mode: if title_mode == "exact" { "exact" } else { "contains" },
        series_mode: if mode == "new" { "new_flag" } else { "all" },
    }))
}

/// The scope's series rules for a show (`normalized_title`), or pinned to the channels
/// mapped to a tvg_id (`matchingSeriesRules()`), as ids.
async fn matching_series_rules(
    call: &Call<'_>,
    tvg_id: &str,
    title: Option<&str>,
    enabled_only: bool,
) -> laravel::Result<Vec<DvrRecordingRule>> {
    let mut sql = Sql::default();
    sql.push("select id from dvr_recording_rules where ");
    in_scope(&mut sql, "dvr_setting_id", &call.scope);
    sql.push(" and type = 'series'");
    match title
        .map(crate::support::strings::trim)
        .filter(|title| !title.is_empty())
    {
        Some(title) => {
            sql.push(" and normalized_title = ").text(normalize_series_title(title));
        }
        None if !tvg_id.is_empty() => {
            let ids = channel_ids_for_tvg_id(call, tvg_id).await?;
            sql.push(" and ");
            sql.in_ints("channel_id", &ids);
        }
        None => {}
    }
    if enabled_only {
        sql.push(" and enabled = true");
    }
    let mut rules = Vec::new();
    for row in sql.fetch_all().await? {
        if let Some(rule) = DvrRecordingRule::query().find(row.try_get::<i64, _>("id")?).await? {
            rules.push(rule);
        }
    }
    Ok(rules)
}

/// `storeSeriesRule()`: the show's rule created, or its existing rule updated.
async fn store_series_rule(call: &Call<'_>) -> laravel::Result<Response> {
    let rule = match build_series_rule(call).await? {
        Ok(rule) => rule,
        Err(response) => return Ok(response),
    };
    let normalized = normalize_series_title(&rule.title);
    let mut sql = Sql::default();
    sql.push("select id from dvr_recording_rules where ");
    in_scope(&mut sql, "dvr_setting_id", &call.scope);
    sql.push(" and dvr_setting_id = ")
        .int(rule.setting.id)
        .push(" and type = 'series' and normalized_title = ")
        .text(normalized)
        .push(" limit 1");
    let existing_id: Option<i64> = sql
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?;
    let new_only = rule.series_mode == "new_flag";
    let clock = call.clock();
    match existing_id {
        Some(id) => {
            let Some(original) = DvrRecordingRule::query().find(id).await? else {
                return Ok(editor(call.request));
            };
            let mut updated = original.clone();
            updated.channel_id = rule.channel_id;
            updated.series_title = Some(rule.title.clone());
            updated.match_mode = rule.match_mode.into();
            updated.series_mode = rule.series_mode.into();
            updated.new_only = new_only;
            updated.enabled = true;
            let mut saving = crate::xtream::SavingFields {
                kind: updated.r#type.clone(),
                series_title: updated.series_title.clone(),
                dvr_setting_id: updated.dvr_setting_id,
                new_only: updated.new_only,
                series_mode: updated.series_mode.clone(),
                normalized_title: updated.normalized_title.clone(),
                series_key: updated.series_key.clone(),
            };
            crate::xtream::saving_rule(&mut saving);
            updated.series_mode = saving.series_mode;
            updated.normalized_title = saving.normalized_title;
            updated.series_key = saving.series_key;
            // Eloquent saves only a changed model; enabling a disabled rule schedules it
            if updated != original {
                let mut sql = Sql::default();
                sql.push("update dvr_recording_rules set channel_id = ");
                match updated.channel_id {
                    Some(id) => sql.int(id),
                    None => sql.push("null"),
                };
                sql.push(", series_title = ")
                    .text(rule.title.clone())
                    .push(", match_mode = ")
                    .text(updated.match_mode.clone())
                    .push(", series_mode = ")
                    .text(updated.series_mode.clone())
                    .push(", new_only = ")
                    .bool(updated.new_only)
                    .push(", enabled = true, normalized_title = ");
                match updated.normalized_title.clone() {
                    Some(title) => sql.text(title),
                    None => sql.push("null"),
                };
                sql.push(", series_key = ");
                match updated.series_key.clone() {
                    Some(key) => sql.text(key),
                    None => sql.push("null"),
                };
                sql.push(", updated_at = cast(")
                    .text(clock.wall())
                    .push(" as timestamp) where id = ")
                    .int(id);
                if !original.enabled {
                    call.scheduler().schedule_rule_immediately(&updated).await;
                }
                sql.fetch_all().await?;
            }
        }
        None => {
            actions::create_rule(
                &clock,
                vec![
                    ("user_id", RuleValue::Int(Some(rule.setting.user_id))),
                    ("dvr_setting_id", RuleValue::Int(Some(rule.setting.id))),
                    ("type", RuleValue::Text(Some("series".into()))),
                    ("channel_id", RuleValue::Int(rule.channel_id)),
                    ("series_title", RuleValue::Text(Some(rule.title.clone()))),
                    ("match_mode", RuleValue::Text(Some(rule.match_mode.into()))),
                    ("series_mode", RuleValue::Text(Some(rule.series_mode.into()))),
                    ("new_only", RuleValue::Bool(new_only)),
                    (
                        "keep_last",
                        RuleValue::Int(rule.setting.default_series_keep_last.map(i64::from)),
                    ),
                    ("enabled", RuleValue::Bool(true)),
                    (
                        "normalized_title",
                        RuleValue::Text(
                            Some(normalize_series_title(&rule.title))
                                .filter(|title| !crate::support::strings::falsy(title)),
                        ),
                    ),
                    (
                        "series_key",
                        RuleValue::Text(crate::dvr::scheduler::series_key(rule.setting.id, &rule.title)),
                    ),
                ],
            )
            .await?;
        }
    }
    Ok(php_json(
        200,
        &json!({ "success": true, "rules": formatted_series_rules(call).await? }),
    ))
}

/// `destroySeriesRule()`: the matching rules deleted, their upcoming recordings cancelled.
async fn destroy_series_rule(call: &Call<'_>) -> laravel::Result<Response> {
    let tvg_id = call.trimmed_query("tvg_id");
    let title = call.trimmed_query("title");
    if tvg_id.is_empty() && title.is_empty() {
        return Ok(error(400, "tvg_id or title is required"));
    }
    let mut removed = 0;
    for rule in matching_series_rules(call, &tvg_id, Some(&title), false).await? {
        removed += cancel_scheduled(call, &|sql: &mut Sql| {
            sql.push(" and dvr_recording_rule_id = ").int(rule.id);
        })
        .await?;
        actions::delete_rule(rule.id).await?;
    }
    Ok(php_json(
        200,
        &json!({ "success": true, "rules": formatted_series_rules(call).await?, "removed": removed }),
    ))
}

/// `previewSeriesRule()`: the airings in the next week the rule would match.
async fn preview_series_rule(call: &Call<'_>) -> laravel::Result<Response> {
    let rule = match build_series_rule(call).await? {
        Ok(rule) => rule,
        Err(response) => return Ok(response),
    };
    let limit = {
        let requested = call
            .input
            .get("limit")
            .filter(|value| php::truthy(value))
            .map_or(25, php::int);
        requested.clamp(1, 100)
    };
    let unsaved = DvrRecordingRule {
        id: 0,
        user_id: Some(rule.setting.user_id),
        dvr_setting_id: rule.setting.id,
        playlist_auth_id: None,
        r#type: "series".into(),
        programme_id: None,
        series_title: Some(rule.title.clone()),
        channel_id: rule.channel_id,
        epg_channel_id: None,
        source_channel_id: None,
        new_only: rule.series_mode == "new_flag",
        priority: 0,
        start_early_seconds: None,
        end_late_seconds: None,
        keep_last: rule.setting.default_series_keep_last,
        enabled: true,
        manual_start: None,
        manual_end: None,
        series_key: None,
        normalized_title: None,
        series_mode: rule.series_mode.into(),
        match_mode: rule.match_mode.into(),
        tmdb_id: None,
        enable_comskip: None,
        sports_dedup_days: None,
        created_at: None,
        updated_at: None,
        __connection: Default::default(),
    };
    let result = call
        .scheduler()
        .match_series_rule_dry_run(&unsaved, 7 * 24 * 60)
        .await?;
    let matched: Vec<i64> = result.scheduled.iter().chain(&result.skipped).copied().collect();
    let mut matches = Vec::new();
    if !matched.is_empty() {
        let mut sql = Sql::default();
        sql.push("select id, epg_channel_id, title, subtitle, description, start_time, end_time, season, episode, is_new from epg_programmes where ");
        sql.in_ints("id", &matched);
        sql.push(" order by start_time asc limit ").push(&limit.to_string());
        for row in sql.fetch_all().await? {
            let id: i64 = row.try_get("id")?;
            let wall = |column: &str| -> laravel::Result<Value> {
                Ok(channels::wall_clock(&row, column)?
                    .map(|at| app_time::from_wall_clock(at, &call.timezone))
                    .map_or(Value::Null, |at| Value::from(call.iso(at))))
            };
            matches.push(json!({
                "id": id,
                "tvg_id": row.try_get::<Option<String>, _>("epg_channel_id")?,
                "title": row.try_get::<Option<String>, _>("title")?,
                "sub_title": row.try_get::<Option<String>, _>("subtitle")?,
                "description": row.try_get::<Option<String>, _>("description")?,
                "start_time": wall("start_time")?,
                "end_time": wall("end_time")?,
                "season": int_column(&row, "season")?,
                "episode": int_column(&row, "episode")?,
                "is_new": row.try_get::<Option<bool>, _>("is_new")?.unwrap_or(false),
                "will_record": result.scheduled.contains(&id),
            }));
        }
    }
    Ok(php_json(
        200,
        &json!({
            "matches": matches,
            "total": matched.len(),
            "limit": limit,
            "epg_found": true,
            "warn": matched.len() > 50,
        }),
    ))
}

/// A rule's recording count.
async fn recording_count(rule_id: i64) -> laravel::Result<i64> {
    let mut sql = Sql::default();
    sql.push("select count(*) as count from dvr_recordings where dvr_recording_rule_id = ")
        .int(rule_id);
    Ok(sql
        .fetch_all()
        .await?
        .first()
        .map_or(Ok(0), |row| row.try_get("count"))?)
}

/// A rule's pinned channel's EPG channel id, or blank.
async fn rule_tvg_id(rule: &DvrRecordingRule) -> laravel::Result<String> {
    let Some(channel_id) = rule.channel_id else {
        return Ok(String::new());
    };
    let mut sql = Sql::default();
    sql.push("select ec.channel_id from channels c join epg_channels ec on ec.id = c.epg_channel_id where c.id = ")
        .int(channel_id)
        .push(" and c.is_aio_failover_clone = false");
    Ok(sql
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<Option<String>, _>("channel_id"))
        .transpose()?
        .flatten()
        .unwrap_or_default())
}

/// `evaluateSeriesRules()`: the scheduler run for each enabled series rule in scope.
async fn evaluate_series_rules(call: &Call<'_>) -> laravel::Result<Response> {
    let tvg_id = call.trimmed("tvg_id");
    let rules = matching_series_rules(call, &tvg_id, None, true).await?;
    let mut details = Vec::new();
    let mut total = 0;
    for rule in &rules {
        let before = recording_count(rule.id).await?;
        call.scheduler().schedule_rule_immediately(rule).await;
        let created = recording_count(rule.id).await? - before;
        total += created;
        details.push(json!({
            "tvg_id": rule_tvg_id(rule).await?,
            "title": rule.series_title,
            "status": "ok",
            "created": created,
        }));
    }
    if !tvg_id.is_empty() && rules.is_empty() {
        details.push(json!({ "tvg_id": tvg_id, "status": "no_rule" }));
    }
    Ok(php_json(
        200,
        &json!({ "success": true, "scheduled": total, "details": details }),
    ))
}

/// `bulkRemoveSeriesRecordings()`: upcoming recordings of a show or channel cancelled.
async fn bulk_remove(call: &Call<'_>) -> laravel::Result<Response> {
    let tvg_id = call.trimmed("tvg_id");
    let title = call.trimmed("title");
    let remove_scope = call
        .input
        .get("scope")
        .filter(|value| php::truthy(value))
        .map_or_else(|| "title".to_owned(), php::to_string)
        .to_lowercase();
    if tvg_id.is_empty() && title.is_empty() {
        return Ok(error(400, "tvg_id or title is required"));
    }
    if !matches!(remove_scope.as_str(), "title" | "channel") {
        return Ok(error(400, "scope must be 'title' or 'channel'"));
    }
    if remove_scope == "channel" && tvg_id.is_empty() {
        return Ok(error(400, "tvg_id is required when scope is channel"));
    }
    let channel_ids = if tvg_id.is_empty() {
        None
    } else {
        Some(channel_ids_for_tvg_id(call, &tvg_id).await?)
    };
    let normalized = (remove_scope == "title" && !title.is_empty()).then(|| normalize_series_title(&title));
    let now = Clock::utc(call.now);
    let removed = cancel_scheduled(call, &|sql: &mut Sql| {
        sql.push(" and scheduled_start > cast(")
            .text(now.clone())
            .push(" as timestamptz)");
        if let Some(ids) = &channel_ids {
            sql.push(" and ");
            sql.in_ints("channel_id", ids);
        }
        if let Some(normalized) = &normalized {
            sql.push(" and normalized_title = ").text(normalized.clone());
        }
    })
    .await?;
    Ok(php_json(200, &json!({ "success": true, "removed": removed })))
}
