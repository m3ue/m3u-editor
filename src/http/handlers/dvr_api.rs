//! `DispatcharrDvrController`: the Dispatcharr-style DVR API at `/recordings` and
//! `/series-rules`, authenticated with a Sanctum API token (`DispatcharrDvrAuthMiddleware`)
//! and scoped to every DVR setting the token's owner has (`DvrAccessScope`).

use laravel::db::{self, Builder, Condition, Selection, Values, col};
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::dvr::actions::{self, Clock, Target};
use crate::dvr::scheduler::Scheduler;
use crate::http::exceptions;
use crate::http::response::{php_json, redirect};
use crate::http::sanctum::{self, Lookup};
use crate::models::{DvrRecording, DvrRecordingRule, DvrSetting};
use crate::playlist::output::channels;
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
                None => Ok(exceptions::route_not_found(&request)),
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
        None => Ok(exceptions::route_not_found(&request)),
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
        let query = crate::http::query::Query::from_request(self.request);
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
    crate::http::query::Query::from_request(request)
        .get("token")
        .map(Value::from)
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
        // A token id that isn't a number fails the editor's query
        Lookup::Error => return Ok(exceptions::server_error(&request)),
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

/// `whereIn('dvr_setting_id', $this->dvrSettingIds)` on the given column.
fn in_scope(column: &str, scope: &Scope) -> Condition {
    col(column).is_in(scope.setting_ids.clone())
}

/// What `RecordingResource` reads: the recording, its channel's EPG channel and icons, and
/// the playlists that may own its DVR setting.
#[derive(db::FromRow)]
struct RecordingRow {
    id: i64,
    channel_id: Option<i64>,
    status: String,
    user_cancelled: Option<bool>,
    title: Option<String>,
    subtitle: Option<String>,
    description: Option<String>,
    season: Option<i64>,
    episode: Option<i64>,
    scheduled_start: Option<Timestamp>,
    scheduled_end: Option<Timestamp>,
    programme_start: Option<Timestamp>,
    programme_end: Option<Timestamp>,
    actual_start: Option<Timestamp>,
    actual_end: Option<Timestamp>,
    file_path: Option<String>,
    file_size_bytes: Option<i64>,
    error_message: Option<String>,
    uuid: Option<Uuid>,
    proxy_network_id: Option<String>,
    metadata: Option<Value>,
    epg_programme_data: Option<Value>,
    channel_found: Option<i64>,
    channel_logo: Option<String>,
    epg_channel_key: Option<String>,
    epg_icon: Option<String>,
    epg_icon_custom: Option<String>,
    owner_playlist_id: Option<i64>,
    owner_custom_playlist_id: Option<i64>,
    owner_merged_playlist_id: Option<i64>,
}

impl RecordingRow {
    /// `hasFilePath()`.
    fn has_file(&self) -> bool {
        self.status == "completed"
            && self
                .file_path
                .as_deref()
                .is_some_and(|path| !path.is_empty() && path != "0")
    }

    fn user_cancelled(&self) -> bool {
        self.user_cancelled.unwrap_or(false)
    }
}

/// The recordings with their channel, EPG channel and DVR setting (`RecordingRow`).
fn recordings() -> Builder {
    let mut columns: Vec<Selection> = [
        "id",
        "channel_id",
        "status",
        "user_cancelled",
        "title",
        "subtitle",
        "description",
        "season",
        "episode",
        "scheduled_start",
        "scheduled_end",
        "programme_start",
        "programme_end",
        "actual_start",
        "actual_end",
        "file_path",
        "file_size_bytes",
        "error_message",
        "uuid",
        "proxy_network_id",
        "metadata",
        "epg_programme_data",
    ]
    .into_iter()
    .map(|column| col(format!("r.{column}").as_str()).into())
    .collect();
    columns.extend([
        col("c.id").alias("channel_found"),
        col("c.logo").alias("channel_logo"),
        col("ec.channel_id").alias("epg_channel_key"),
        col("ec.icon").alias("epg_icon"),
        col("ec.icon_custom").alias("epg_icon_custom"),
        col("s.playlist_id").alias("owner_playlist_id"),
        col("s.custom_playlist_id").alias("owner_custom_playlist_id"),
        col("s.merged_playlist_id").alias("owner_merged_playlist_id"),
    ]);
    db::table("dvr_recordings as r")
        .left_join(
            "channels as c",
            col("c.id").eq(col("r.channel_id")) & col("c.is_aio_failover_clone").eq(false),
        )
        .left_join("epg_channels as ec", col("ec.id").eq(col("c.epg_channel_id")))
        .left_join("dvr_settings as s", col("s.id").eq(col("r.dvr_setting_id")))
        .select(columns)
}

/// `visibleRecordings()`: the scope's recordings, less cancelled and purged ones.
fn visible_recordings(scope: &Scope) -> Builder {
    recordings()
        .filter(in_scope("r.dvr_setting_id", scope))
        .filter(col("r.status").is_not_in(["cancelled", "purged"]))
}

async fn find_recording(call: &Call<'_>, id: i64) -> laravel::Result<Option<RecordingRow>> {
    visible_recordings(&call.scope).filter(col("r.id").eq(id)).first().await
}

/// A JSON column as its `array` cast reads it.
fn json_column(value: &Option<Value>) -> Value {
    value.clone().map_or(Value::Null, php::decoded_as_array)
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
async fn recording_resource(call: &Call<'_>, row: &RecordingRow) -> laravel::Result<Value> {
    let id = row.id;
    let status = row.status.as_str();
    let programme_data = json_column(&row.epg_programme_data);
    let metadata = json_column(&row.metadata);
    let path = row.file_path.as_deref();
    let is_completed = status == "completed";
    let is_live = row.proxy_network_id.is_some() && matches!(status, "recording" | "post_processing");
    let has_file = is_completed && path.is_some_and(|path| !path.is_empty() && path != "0");
    let file_url = if is_live {
        Some(format!("/recordings/{id}/hls/index.m3u8"))
    } else if has_file {
        Some(file_path(id))
    } else {
        None
    };
    let iso = |at: Option<Timestamp>| at.map_or(Value::Null, |at| Value::from(call.iso(at)));
    let programme_start = row.programme_start.or(row.scheduled_start);
    let programme_end = row.programme_end.or(row.scheduled_end);
    let tvg_id = programme_data
        .get("epg_channel_id")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| row.epg_channel_key.clone().map(Value::from))
        .unwrap_or(Value::Null);
    Ok(json!({
        "id": id,
        "channel": row.channel_id,
        "start_time": iso(row.scheduled_start),
        "end_time": iso(row.scheduled_end),
        "task_id": null,
        "custom_properties": {
            "status": dispatcharr_status(status, row.user_cancelled()),
            "program": {
                "id": null,
                "tvg_id": tvg_id,
                "title": row.title,
                "sub_title": row.subtitle,
                "description": row.description,
                "start_time": programme_start.map(|at| call.iso(at)),
                "end_time": programme_end.map(|at| call.iso(at)),
                "season": row.season,
                "episode": row.episode,
            },
            "season": row.season,
            "episode": row.episode,
            "rating": programme_data.get("rating").filter(|value| !value.is_null()).cloned().unwrap_or(Value::Null),
            "poster_url": poster_url(call, row, &metadata, &programme_data).await?,
            "file_url": file_url,
            "output_file_url": if is_completed { file_url.clone().map_or(Value::Null, Value::from) } else { Value::Null },
            "file_name": path.filter(|path| !path.is_empty() && *path != "0").map(crate::support::php_url::basename),
            "bytes_written": row.file_size_bytes,
            "started_at": iso(row.actual_start),
            "ended_at": iso(row.actual_end),
            "interrupted_reason": if status == "failed" { row.error_message.clone().map_or(Value::Null, Value::from) } else { Value::Null },
            "uuid": row.uuid.map(|uuid| uuid.to_string()),
        },
    }))
}

/// `posterUrl()`: the best artwork (TMDB, TVMaze, the programme's icon, the channel's),
/// through the logo proxy when the setting's owning playlist uses it.
async fn poster_url(
    call: &Call<'_>,
    row: &RecordingRow,
    metadata: &Value,
    programme_data: &Value,
) -> laravel::Result<Value> {
    let nested = |source: &str| {
        metadata
            .get(source)
            .and_then(|entry| entry.get("poster_url"))
            .filter(|value| !value.is_null())
            .cloned()
    };
    // `getEpgProgrammeIconAttribute()` and `getChannelIconAttribute()`
    let programme_icon = (!empty(programme_data.get("icon"))).then(|| programme_data["icon"].clone());
    let channel_icon = if row.channel_found.is_some() {
        let filled = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty() && text != "0");
        if filled(&row.epg_icon_custom) {
            row.epg_icon_custom.clone().map(Value::from)
        } else if filled(&row.epg_icon) {
            row.epg_icon.clone().map(Value::from)
        } else {
            row.channel_logo
                .clone()
                .filter(|logo| !logo.is_empty() && logo != "0")
                .map(Value::from)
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
    for (kind, id) in [
        (Kind::Standard, row.owner_playlist_id),
        (Kind::Custom, row.owner_custom_playlist_id),
        (Kind::Merged, row.owner_merged_playlist_id),
    ] {
        if let Some(id) = id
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
        crate::playlist::output::m3u::Environment::new(crate::http::root_url(call.request), call.settings.clone());
    Ok(match poster {
        Value::String(url) => environment
            .proxy_image_url(Some(&url), "poster")
            .map_or(Value::Null, Value::from),
        other => other,
    })
}

/// `index()`: every visible recording by start.
async fn index(call: &Call<'_>) -> laravel::Result<Response> {
    let rows = visible_recordings(&call.scope)
        .order_by(col("r.scheduled_start").asc())
        .get::<RecordingRow>()
        .await?;
    let mut recordings = Vec::new();
    for row in rows {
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

/// One of the owner's channels, as `findChannel()` reads it.
#[derive(db::FromRow)]
struct OwnedChannel {
    playlist_id: Option<i64>,
    title: Option<String>,
    title_custom: Option<String>,
    name: Option<String>,
}

/// `DvrAccessScope::findChannel()`: one of the owner's channels.
async fn find_channel(call: &Call<'_>, channel_id: i64) -> laravel::Result<Option<OwnedChannel>> {
    db::table("channels")
        .select(["playlist_id", "title", "title_custom", "name"])
        .filter(
            col("user_id").eq(call.scope.user_id) & col("id").eq(channel_id) & col("is_aio_failover_clone").eq(false),
        )
        .first()
        .await
}

/// `DvrAccessScope::channelIdsForTvgId()`: the owner's channels mapped to this EPG channel
/// id, lowest number first.
async fn channel_ids_for_tvg_id(call: &Call<'_>, tvg_id: &str) -> laravel::Result<Vec<i64>> {
    let mapped = db::table("epg_channels")
        .filter(col("channels.epg_channel_id").eq(col("epg_channels.id")) & col("channel_id").eq(tvg_id));
    db::table("channels")
        .filter(col("user_id").eq(call.scope.user_id))
        .filter(db::exists(mapped))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .order_by(col("channels.channel").asc())
        .pluck::<i64>("channels.id")
        .await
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
    let playlist_id = channel.playlist_id;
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
        let owned = channels::related(&owner)
            .await?
            .filter(col("channels.id").eq(channel_id))
            .exists()
            .await?;
        if owned {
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
    // `Carbon::parse()` throws on text it can't read
    let (Ok(start_at), Ok(end_at)) = (date_value(call, start), date_value(call, end)) else {
        return Ok(exceptions::server_error(call.request));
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
        return Ok(exceptions::server_error(call.request));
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

    let overlapping = DvrRecordingRule::query()
        .filter(in_scope("dvr_setting_id", &call.scope))
        .filter(
            DvrRecordingRule::dvr_setting_id.eq(setting.id)
                & DvrRecordingRule::r#type.eq("manual")
                & DvrRecordingRule::enabled.eq(true)
                & DvrRecordingRule::channel_id.eq(channel_id)
                & DvrRecordingRule::manual_start.lt(Clock::utc(end_at))
                & DvrRecordingRule::manual_end.gt(Clock::utc(start_at)),
        )
        .value(DvrRecordingRule::id)
        .await?;
    if let Some(rule_id) = overlapping {
        let recording = DvrRecording::query()
            .filter(DvrRecording::dvr_recording_rule_id.eq(rule_id))
            .order_by(DvrRecording::id.desc())
            .value(DvrRecording::id)
            .await?;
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
        channel
            .title_custom
            .or(channel.title)
            .or(channel.name)
            .unwrap_or_default()
    } else {
        program_title
    };
    let padding = |seconds: i16| i64::from(if is_epg_based { seconds } else { 0 });
    let clock = call.clock();
    let rule = actions::create_rule(
        &clock,
        Values::new()
            .set("user_id", setting.user_id)
            .set("dvr_setting_id", setting.id)
            .set("type", "manual")
            .set("channel_id", channel_id)
            .set("series_title", title)
            .set("match_mode", "exact")
            .set("manual_start", Clock::utc(start_at))
            .set("manual_end", Clock::utc(end_at))
            .set("start_early_seconds", padding(setting.default_start_early_seconds))
            .set("end_late_seconds", padding(setting.default_end_late_seconds))
            .set("enabled", true),
    )
    .await?;

    let created = recordings()
        .filter(col("r.dvr_recording_rule_id").eq(rule.id))
        .order_by(col("r.id").desc())
        .first::<RecordingRow>()
        .await?;
    let Some(row) = created else {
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
    let clock = call.clock();
    if matches!(row.status.as_str(), "scheduled" | "recording")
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
    if !matches!(row.status.as_str(), "scheduled" | "recording") {
        return Ok(failure(
            409,
            &format!(
                "Recording is already {}",
                dispatcharr_status(&row.status, row.user_cancelled())
            ),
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
    let status = row.status.as_str();
    if status == "recording" {
        return Ok(failure(
            409,
            "A recording that is already in progress cannot be extended",
        ));
    }
    if status != "scheduled" {
        return Ok(failure(400, "Recording has already finished"));
    }
    // `$recording->scheduled_end->addMinutes()` on a null end throws
    let Some(end) = row.scheduled_end else {
        return Ok(exceptions::server_error(call.request));
    };
    let new_end = end
        .to_zoned_datetime(call.timezone.clone())
        .checked_add(laravel::time::Span::new().minutes(extra))
        .map_or(end, |at| at.timestamp());
    DvrRecording::query()
        .filter(DvrRecording::id.eq(id))
        .update_values(
            Values::new()
                .set("scheduled_end", Clock::utc(new_end))
                .set("updated_at", call.clock().wall()),
        )
        .await?;
    Ok(php_json(
        200,
        &json!({ "success": true, "new_end_time": call.iso(new_end) }),
    ))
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
    let title_changed = !title.is_empty() && row.title.as_deref() != Some(title.as_str());
    let description_changed = !description.is_empty() && row.description.as_deref() != Some(description.as_str());
    if title_changed || description_changed {
        let mut changes = Values::new();
        if title_changed {
            changes = changes.set("title", title);
        }
        if description_changed {
            changes = changes.set("description", description);
        }
        DvrRecording::query()
            .filter(DvrRecording::id.eq(id))
            .update_values(changes.set("updated_at", call.clock().wall()))
            .await?;
    }
    if row.has_file() {
        crate::jobs::IntegrateDvrRecordingToVod::queue(id).await?;
    }
    Ok(php_json(200, &json!({ "success": true })))
}

/// `refreshArtwork()`: metadata enrichment queued again for a completed recording.
async fn refresh_artwork(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    let Some(row) = find_recording(call, id).await? else {
        return Ok(not_found());
    };
    if !row.has_file() {
        return Ok(failure(400, "Artwork can only be refreshed for a completed recording"));
    }
    let enrichment = db::table("dvr_recordings as r")
        .join("dvr_settings as s", col("s.id").eq(col("r.dvr_setting_id")))
        .filter(col("r.id").eq(id))
        .value::<bool>("s.enable_metadata_enrichment")
        .await?
        .unwrap_or(false);
    if !enrichment {
        return Ok(failure(400, "Metadata enrichment is disabled for this DVR"));
    }
    crate::jobs::EnrichDvrMetadata::queue(id).await?;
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
    if !row.has_file() {
        return Ok(failure(400, "Recording file is not available"));
    }
    crate::jobs::ProcessComskipOnRecording::queue(id).await?;
    Ok(php_json(200, &json!({ "success": true, "queued": true })))
}

/// `cancelScheduled()`: every still-scheduled recording the condition selects cancelled, in
/// id order.
async fn cancel_scheduled(call: &Call<'_>, condition: Condition) -> laravel::Result<i64> {
    let targets = Target::query()
        .filter(in_scope("dvr_setting_id", &call.scope))
        .filter(condition)
        .filter(col("status").eq("scheduled"))
        .order_by(col("id").asc())
        .get::<Target>()
        .await?;
    let clock = call.clock();
    for target in &targets {
        actions::cancel(&clock, target).await?;
    }
    Ok(targets.len() as i64)
}

/// `bulkDeleteUpcoming()`: every scheduled recording that hasn't started cancelled.
async fn bulk_delete_upcoming(call: &Call<'_>) -> laravel::Result<Response> {
    let removed = cancel_scheduled(call, col("scheduled_start").gt(Clock::utc(call.now))).await?;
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
    if row.proxy_network_id.is_some() && matches!(row.status.as_str(), "recording" | "post_processing") {
        return super::dvr_stream::serve_live_playlist(call.request, &recording).await;
    }
    if row.has_file() {
        // `redirect()->to()`: an absolute URL, the path's trailing slash trimmed before any
        // query is put back
        let query = crate::http::query::Query::from_request(call.request);
        let token = query.get("token").filter(|token| !token.is_empty() && *token != "0");
        let target = match token {
            Some(token) => format!(
                "{}?token={}",
                file_path(id).trim_end_matches('/'),
                crate::support::url::urlencode(token)
            ),
            None => file_path(id).trim_end_matches('/').to_owned(),
        };
        return Ok(redirect(
            &format!("{}{target}", crate::http::root_url(call.request)),
            None,
        ));
    }
    Ok(not_found())
}

/// A series rule as `SeriesRuleResource` reads it, with its pinned channel's EPG channel id.
#[derive(db::FromRow)]
struct SeriesRuleRow {
    id: i64,
    channel_id: Option<i64>,
    series_title: Option<String>,
    series_mode: Option<String>,
    match_mode: Option<String>,
    enabled: Option<bool>,
    epg_channel_key: Option<String>,
}

/// `SeriesRuleResource` for the scope's series rules, oldest first.
async fn formatted_series_rules(call: &Call<'_>) -> laravel::Result<Value> {
    let rows = db::table("dvr_recording_rules as r")
        .left_join(
            "channels as c",
            col("c.id").eq(col("r.channel_id")) & col("c.is_aio_failover_clone").eq(false),
        )
        .left_join("epg_channels as ec", col("ec.id").eq(col("c.epg_channel_id")))
        .select([
            col("r.id").into(),
            col("r.channel_id").into(),
            col("r.series_title").into(),
            col("r.series_mode").into(),
            col("r.match_mode").into(),
            col("r.enabled").into(),
            col("ec.channel_id").alias("epg_channel_key"),
        ] as [Selection; 7])
        .filter(in_scope("r.dvr_setting_id", &call.scope) & col("r.type").eq("series"))
        .order_by(col("r.created_at").asc())
        .get::<SeriesRuleRow>()
        .await?;
    let mut rules = Vec::new();
    for row in rows {
        let mut rule = Map::new();
        rule.insert("id".into(), Value::from(row.id));
        rule.insert("tvg_id".into(), Value::from(row.epg_channel_key.unwrap_or_default()));
        rule.insert(
            "mode".into(),
            Value::from(if row.series_mode.as_deref() == Some("new_flag") {
                "new"
            } else {
                "all"
            }),
        );
        if let Some(title) = row.series_title {
            rule.insert("title".into(), Value::from(title));
        }
        rule.insert(
            "title_mode".into(),
            Value::from(if row.match_mode.as_deref() == Some("exact") {
                "exact"
            } else {
                "contains"
            }),
        );
        rule.insert("description".into(), Value::from(""));
        rule.insert("description_mode".into(), Value::from("contains"));
        if let Some(channel_id) = row.channel_id {
            rule.insert("channel_id".into(), Value::from(channel_id));
        }
        rule.insert("enabled".into(), Value::from(row.enabled.unwrap_or(false)));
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
    let show = match title
        .map(crate::support::strings::trim)
        .filter(|title| !title.is_empty())
    {
        Some(title) => Some(DvrRecordingRule::normalized_title.eq(normalize_series_title(title))),
        None if !tvg_id.is_empty() => {
            Some(DvrRecordingRule::channel_id.is_in(channel_ids_for_tvg_id(call, tvg_id).await?))
        }
        None => None,
    };
    DvrRecordingRule::query()
        .filter(in_scope("dvr_setting_id", &call.scope) & DvrRecordingRule::r#type.eq("series"))
        .filter(show)
        .when(enabled_only, |query| query.filter(DvrRecordingRule::enabled.eq(true)))
        .get()
        .await
}

/// `storeSeriesRule()`: the show's rule created, or its existing rule updated.
async fn store_series_rule(call: &Call<'_>) -> laravel::Result<Response> {
    let rule = match build_series_rule(call).await? {
        Ok(rule) => rule,
        Err(response) => return Ok(response),
    };
    let normalized = normalize_series_title(&rule.title);
    let existing = DvrRecordingRule::query()
        .filter(in_scope("dvr_setting_id", &call.scope))
        .filter(
            DvrRecordingRule::dvr_setting_id.eq(rule.setting.id)
                & DvrRecordingRule::r#type.eq("series")
                & DvrRecordingRule::normalized_title.eq(normalized),
        )
        .first()
        .await?;
    let new_only = rule.series_mode == "new_flag";
    let clock = call.clock();
    match existing {
        Some(original) => {
            let id = original.id;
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
                if !original.enabled {
                    call.scheduler().schedule_rule_immediately(&updated).await;
                }
                DvrRecordingRule::query()
                    .filter(DvrRecordingRule::id.eq(id))
                    .update_values(
                        Values::new()
                            .set("channel_id", updated.channel_id)
                            .set("series_title", rule.title.as_str())
                            .set("match_mode", updated.match_mode.as_str())
                            .set("series_mode", updated.series_mode.as_str())
                            .set("new_only", updated.new_only)
                            .set("enabled", true)
                            .set("normalized_title", updated.normalized_title.clone())
                            .set("series_key", updated.series_key.clone())
                            .set("updated_at", clock.wall()),
                    )
                    .await?;
            }
        }
        None => {
            let normalized_title =
                Some(normalize_series_title(&rule.title)).filter(|title| !crate::support::strings::falsy(title));
            actions::create_rule(
                &clock,
                Values::new()
                    .set("user_id", rule.setting.user_id)
                    .set("dvr_setting_id", rule.setting.id)
                    .set("type", "series")
                    .set("channel_id", rule.channel_id)
                    .set("series_title", rule.title.as_str())
                    .set("match_mode", rule.match_mode)
                    .set("series_mode", rule.series_mode)
                    .set("new_only", new_only)
                    .set("keep_last", rule.setting.default_series_keep_last)
                    .set("enabled", true)
                    .set("normalized_title", normalized_title)
                    .set(
                        "series_key",
                        crate::dvr::scheduler::series_key(rule.setting.id, &rule.title),
                    ),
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
        removed += cancel_scheduled(call, col("dvr_recording_rule_id").eq(rule.id)).await?;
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
        // The editor's columns (row width can change the order `start_time` ties come back in)
        let programmes = db::table("epg_programmes")
            .select([
                "id",
                "epg_channel_id",
                "title",
                "subtitle",
                "description",
                "start_time",
                "end_time",
                "season",
                "episode",
                "is_new",
            ])
            .filter(col("id").is_in(matched.clone()))
            .order_by(col("start_time").asc())
            .limit(u64::try_from(limit).unwrap_or(25))
            .get::<PreviewProgramme>()
            .await?;
        for programme in programmes {
            let local = |at: Timestamp| Value::from(call.iso(app_time::from_wall_clock(at, &call.timezone)));
            matches.push(json!({
                "id": programme.id,
                "tvg_id": programme.epg_channel_id,
                "title": programme.title,
                "sub_title": programme.subtitle,
                "description": programme.description,
                "start_time": local(programme.start_time),
                "end_time": programme.end_time.map_or(Value::Null, local),
                "season": programme.season,
                "episode": programme.episode,
                "is_new": programme.is_new,
                "will_record": result.scheduled.contains(&programme.id),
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

/// A guide programme as the series rule preview lists it. Its times are the editor's wall
/// clock.
#[derive(db::FromRow)]
struct PreviewProgramme {
    id: i64,
    epg_channel_id: String,
    title: String,
    subtitle: Option<String>,
    description: Option<String>,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    season: Option<i16>,
    episode: Option<i16>,
    is_new: bool,
}

/// A rule's recording count.
async fn recording_count(rule_id: i64) -> laravel::Result<i64> {
    let count = DvrRecording::query()
        .filter(DvrRecording::dvr_recording_rule_id.eq(rule_id))
        .count()
        .await?;
    Ok(i64::try_from(count).unwrap_or(i64::MAX))
}

/// A rule's pinned channel's EPG channel id, or blank.
async fn rule_tvg_id(rule: &DvrRecordingRule) -> laravel::Result<String> {
    let Some(channel_id) = rule.channel_id else {
        return Ok(String::new());
    };
    Ok(db::table("channels as c")
        .join("epg_channels as ec", col("ec.id").eq(col("c.epg_channel_id")))
        .filter(col("c.id").eq(channel_id) & col("c.is_aio_failover_clone").eq(false))
        .value::<String>("ec.channel_id")
        .await?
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
    let mut condition = col("scheduled_start").gt(Clock::utc(call.now));
    if let Some(ids) = channel_ids {
        condition &= col("channel_id").is_in(ids);
    }
    if let Some(normalized) = normalized {
        condition &= col("normalized_title").eq(normalized);
    }
    let removed = cancel_scheduled(call, condition).await?;
    Ok(php_json(200, &json!({ "success": true, "removed": removed })))
}
