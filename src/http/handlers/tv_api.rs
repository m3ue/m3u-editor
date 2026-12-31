//! `TvApiController`: the M3U TV app's own API under `/api/tv/{username}/{password}/`, for any
//! playlist login: notifications (and the device registry the poll keeps), read receipts,
//! Reverb channel auth, push tokens, stopping its player stream, and log uploads.

use hmac::{Hmac, KeyInit, Mac};
use laravel::db::{self, Builder, Condition, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::http::exceptions;
use crate::http::input::Input;
use crate::http::middleware::throttle::throttle;
use crate::http::response::php_json;
use crate::http::validation;
use crate::playlist::output::series::merged_series_condition;
use crate::playlist::output::{Kind, Playlist};
use crate::support::eloquent::{self, Cast, Shape};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use crate::xtream::{AuthMethod, Login, login};

/// The log's rules, with `TvDeviceLog::MAX_BYTES`, and `KEEP_PER_DEVICE`.
const LOG_RULES: &str = "required|string|max:1048576";
const LOGS_KEPT: usize = 10;

const NOTIFICATION: Shape = Shape {
    table: "tv_notifications",
    casts: &[
        ("read_at", Cast::DateTime),
        ("admin_only", Cast::Boolean),
        ("metadata", Cast::Array),
    ],
    excludes_clones: false,
    accessor: None,
};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/api/tv/{username}/{password}/notifications",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            notifications(request, username, password)
        },
    );
    router.post(
        "/api/tv/{username}/{password}/notifications/{id}/read",
        |Params((username, password, id)): Params<(String, String, String)>, request: Request| {
            mark_read(request, username, password, id)
        },
    );
    router.post(
        "/api/tv/{username}/{password}/broadcasting/auth",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            broadcasting_auth(request, username, password)
        },
    );
    router.post(
        "/api/tv/{username}/{password}/push/subscribe",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            register_push_token(request, username, password)
        },
    );
    router.delete(
        "/api/tv/{username}/{password}/push/unsubscribe",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            unregister_push_token(request, username, password)
        },
    );
    router.post(
        "/api/tv/{username}/{password}/player-stream/stop",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            stop_player_stream(request, username, password)
        },
    );
    router.post(
        "/api/tv/{username}/{password}/logs",
        |Params((username, password)): Params<(String, String)>, request: Request| {
            upload_logs(request, username, password)
        },
    );
}

/// `resolveAuth()`: the login, whether it's an admin's own, its Playlist Auth, and
/// its private Reverb channel.
struct Auth {
    login: Login,
    is_admin: bool,
    playlist_auth_id: Option<i64>,
    channel: String,
}

async fn resolve_auth(username: &str, password: &str) -> laravel::Result<Option<Auth>> {
    if missing(username) || missing(password) {
        return Ok(None);
    }
    let settings = GeneralSettings::load().await?;
    let now = app_time::wall_clock(app_time::instant(), &settings.timezone());
    let Some(login) = login::credentials(username, password, now).await? else {
        return Ok(None);
    };
    let playlist_auth_id = match login.method {
        AuthMethod::PlaylistAuth => login.playlist_auth.as_ref().map(|auth| auth.id),
        _ => None,
    };
    let is_admin = login.method == AuthMethod::OwnerAuth && user_is_admin(login.playlist.user_id).await?;
    let kind = login.playlist.kind.morph();
    let uuid = &login.playlist.uuid;
    let channel = if is_admin {
        format!("private-tv.{kind}-admin.{uuid}")
    } else {
        match playlist_auth_id {
            Some(id) => format!("private-tv.{kind}.{uuid}.{id}"),
            None => format!("private-tv.{kind}.{uuid}"),
        }
    };
    Ok(Some(Auth {
        login,
        is_admin,
        playlist_auth_id,
        channel,
    }))
}

/// PHP's falsy text: empty or `"0"`.
fn missing(text: &str) -> bool {
    text.is_empty() || text == "0"
}

/// `resolveAuth()`'s 401 for a login it can't resolve.
fn unauthorized(request: &Request, username: &str, password: &str) -> Response {
    let message = if missing(username) || missing(password) {
        "Missing credentials."
    } else {
        "Invalid credentials."
    };
    exceptions::abort(request, 401, message)
}

async fn user_is_admin(user_id: i64) -> laravel::Result<bool> {
    Ok(db::table("users")
        .filter(col("id").eq(user_id))
        .value::<bool>("is_admin")
        .await?
        .unwrap_or(false))
}

/// `now()` as the editor writes it into a `timestamp` column, to the second.
fn stamp(timezone: &TimeZone) -> DateTime {
    app_time::to_second(app_time::now(timezone))
        .to_zoned_datetime(TimeZone::UTC)
        .datetime()
}

fn input(request: &Request) -> Input {
    super::xtream::input(request)
}

fn query(request: &Request) -> Map<String, Value> {
    crate::http::input::parse_str(request.uri().query().unwrap_or(""))
}

/// `scopeToNotifiable()`: the playlist's notifications, and an alias's target playlist's
/// broadcast ones.
async fn notifiable_scope(playlist: &Playlist) -> laravel::Result<Condition> {
    let own = col("notifiable_type").eq(playlist.kind.morph()) & col("notifiable_id").eq(playlist.id);
    if playlist.kind == Kind::Alias
        && let Some(target) = crate::xtream::features::effective_playlist(playlist).await?
    {
        return Ok(own
            | (col("notifiable_type").eq(target.kind.morph())
                & col("notifiable_id").eq(target.id)
                & col("playlist_auth_id").is_null()
                & col("admin_only").eq(false)));
    }
    Ok(own)
}

/// The login's notifications: its playlist's (`scopeToNotifiable()`), less admin-only ones for
/// anyone but an admin.
async fn visible_notifications(auth: &Auth) -> laravel::Result<Builder> {
    Ok(db::table("tv_notifications")
        .filter(notifiable_scope(&auth.login.playlist).await?)
        .when(!auth.is_admin, |query| query.filter(col("admin_only").eq(false))))
}

/// `notifications()`: the login's unread notifications (newest 50), the configured channels,
/// whether the device was revoked, and how to reach Reverb.
async fn notifications(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let input = input(&request);

    let unread = match auth.playlist_auth_id {
        None => col("playlist_auth_id").is_null() & col("read_at").is_null(),
        Some(id) => {
            let read = db::table("tv_notification_reads").filter(
                col("tv_notifications.id").eq(col("tv_notification_reads.tv_notification_id"))
                    & col("playlist_auth_id").eq(id),
            );
            (col("playlist_auth_id").eq(id) & col("read_at").is_null())
                | (col("playlist_auth_id").is_null() & !db::exists(read))
        }
    };
    let channels = input.filled("channels").then(|| match input.get("channels") {
        Some(Value::Array(items)) => items.iter().map(php::to_string).collect(),
        Some(Value::Object(items)) => items.values().map(php::to_string).collect(),
        Some(value) => vec![php::to_string(value)],
        None => Vec::<String>::new(),
    });
    let rows = visible_notifications(&auth)
        .await?
        // Every column as JSON in table order, which `toArray()` (`eloquent::to_array()`)
        // reads; the builder has no row-to-JSON selection
        .select([db::raw!("row_to_json(tv_notifications)::text").alias("row")])
        .filter(unread)
        .when_some(channels, |query, channels| query.filter(col("channel").is_in(channels)))
        .order_by(col("created_at").desc())
        .limit(50)
        .pluck::<String>("row")
        .await?;
    let mut notifications = Vec::new();
    for text in rows {
        if let Ok(Value::Object(columns)) = serde_json::from_str::<Value>(&text) {
            notifications.push(Value::Object(eloquent::to_array(&NOTIFICATION, columns, &timezone)));
        }
    }

    let available: Vec<Value> = crate::playlist::output::items(settings.value("tv_notification_channels"))
        .iter()
        .map(|channel| {
            let field = |key: &str| {
                channel
                    .get(key)
                    .filter(|value| !value.is_null())
                    .map_or_else(String::new, php::to_string)
            };
            (field("name"), field("label"))
        })
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, label)| json!({ "name": name, "label": label }))
        .collect();

    let revoked = touch_device(&request, &auth, &timezone).await?;
    let (host, port, secure) = host_and_port(&request);
    Ok(php_json(
        200,
        &json!({
            "notifiable_id": auth.login.playlist.id,
            "notifiable_type": auth.login.playlist.kind.morph(),
            "is_admin": auth.is_admin,
            "notifications": notifications,
            "available_channels": available,
            "device_revoked": revoked,
            "reverb": {
                "host": host,
                "port": port,
                "scheme": if secure { "wss" } else { "ws" },
                "app_key": crate::app::REVERB_APP_KEY,
                "channel": auth.channel,
            },
        }),
    ))
}

/// `getHost()`, `getPort()` and `isSecure()` from the request's scheme and host.
fn host_and_port(request: &Request) -> (String, i64, bool) {
    let scheme_and_host = crate::http::scheme_and_host(request);
    let secure = scheme_and_host.starts_with("https://");
    let authority = scheme_and_host
        .split_once("://")
        .map_or(scheme_and_host.as_str(), |(_, rest)| rest);
    let (host, port) = match authority
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
    {
        Some((host, port)) => (host.to_owned(), port.parse().unwrap_or(0)),
        None => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    (host, port, secure)
}

/// `Str::limit($value, $limit, '') ?: null`.
fn limited(value: Option<&Value>, limit: usize) -> Option<String> {
    let text = value.map(php::to_string).unwrap_or_default();
    let limited: String = text.chars().take(limit).collect();
    (!limited.is_empty() && limited != "0").then_some(limited)
}

/// `touchDeviceRegistry()`: the device's registry row kept current (at most every five
/// minutes unless it changed). `true` when the device was revoked.
async fn touch_device(request: &Request, auth: &Auth, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<bool> {
    let query = query(request);
    let device_id = query.get("device_id").map(php::to_string).unwrap_or_default();
    if device_id.is_empty() || device_id.chars().count() > 128 {
        return Ok(false);
    }
    let existing = db::table("tv_devices")
        .select([
            "notifiable_type",
            "notifiable_id",
            "playlist_auth_id",
            "device_name",
            "platform",
            "app_version",
            "last_seen_at",
            "revoked_at",
        ])
        .filter(col("device_id").eq(device_id.as_str()))
        .first::<TvDevice>()
        .await?;
    if existing.as_ref().is_some_and(|device| device.revoked_at.is_some()) {
        return Ok(true);
    }
    let device_name = limited(query.get("device_name"), 250);
    let platform = limited(query.get("platform"), 30);
    let app_version = limited(query.get("app_version"), 30);
    let now = app_time::to_second(app_time::now(timezone));

    if let Some(device) = existing {
        let stale = device
            .last_seen_at
            .is_none_or(|seen| seen.as_second() < now.as_second() - 300);
        let unchanged = device.notifiable_type.unwrap_or_default() == auth.login.playlist.kind.morph()
            && device.notifiable_id == Some(auth.login.playlist.id)
            && device.playlist_auth_id == auth.playlist_auth_id
            && device.device_name.unwrap_or_default() == device_name.clone().unwrap_or_default()
            && device.platform.unwrap_or_default() == platform.clone().unwrap_or_default()
            && device.app_version.unwrap_or_default() == app_version.clone().unwrap_or_default();
        if !stale && unchanged {
            return Ok(false);
        }
    }
    // `upsert()`: insert, or update everything but `created_at` on the device id
    let stamp = stamp(timezone);
    db::table("tv_devices")
        .upsert(
            Values::new()
                .set("notifiable_type", auth.login.playlist.kind.morph())
                .set("notifiable_id", auth.login.playlist.id)
                .set("playlist_auth_id", auth.playlist_auth_id)
                .set("device_name", device_name)
                .set("platform", platform)
                .set("app_version", app_version)
                .set("last_ip", request.ip().to_string())
                .set("device_id", device_id)
                .set("last_seen_at", stamp)
                .set("created_at", stamp)
                .set("updated_at", stamp),
            ["device_id"],
            [
                "notifiable_type",
                "notifiable_id",
                "playlist_auth_id",
                "device_name",
                "platform",
                "app_version",
                "last_ip",
                "last_seen_at",
                "updated_at",
            ],
        )
        .await?;
    Ok(false)
}

/// A `tv_devices` row as `touchDeviceRegistry()` compares it.
#[derive(db::FromRow)]
struct TvDevice {
    notifiable_type: Option<String>,
    notifiable_id: Option<i64>,
    playlist_auth_id: Option<i64>,
    device_name: Option<String>,
    platform: Option<String>,
    app_version: Option<String>,
    last_seen_at: Option<Timestamp>,
    revoked_at: Option<Timestamp>,
}

/// `markRead()`: the login's own notification marked read, or a broadcast one recorded as
/// read for its Playlist Auth.
async fn mark_read(request: Request, username: String, password: String, id: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    // `tv_notifications.id` is a Postgres uuid: anything else fails the query, as in PHP, so
    // the cast stays in the SQL
    let owner_scope = match auth.playlist_auth_id {
        None => col("playlist_auth_id").is_null(),
        Some(id) => col("playlist_auth_id").eq(id) | col("playlist_auth_id").is_null(),
    };
    let found = visible_notifications(&auth)
        .await?
        .select(["id", "playlist_auth_id"])
        .filter(col("id").eq(db::raw!("cast({id} as uuid)")))
        .filter(owner_scope)
        .first::<(laravel::str::Uuid, Option<i64>)>()
        .await;
    // `firstOrFail()`; an id that isn't a uuid fails the query
    let (notification_id, owner) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return Ok(exceptions::model_not_found(&request, "TvNotification", &[])),
        Err(_) => return Ok(exceptions::server_error(&request)),
    };
    let stamp = stamp(&GeneralSettings::load().await?.timezone());
    match (auth.playlist_auth_id, owner) {
        (Some(auth_id), None) => {
            // `firstOrCreate()`
            let reads = db::table("tv_notification_reads");
            let read = reads
                .clone()
                .filter(col("tv_notification_id").eq(notification_id) & col("playlist_auth_id").eq(auth_id));
            if !read.exists().await? {
                reads
                    .insert(
                        Values::new()
                            .set("tv_notification_id", notification_id)
                            .set("playlist_auth_id", auth_id)
                            .set("read_at", stamp),
                    )
                    .await?;
            }
        }
        _ => {
            db::table("tv_notifications")
                .filter(col("id").eq(notification_id))
                .update(Values::new().set("read_at", stamp).set("updated_at", stamp))
                .await?;
        }
    }
    Ok(php_json(200, &json!({ "ok": true })))
}

/// `broadcastingAuth()`: Reverb's signature for the login's own private channel.
async fn broadcasting_auth(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let input = input(&request);
    let channel_name = input
        .get("channel_name")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    if channel_name.as_deref() != Some(auth.channel.as_str()) {
        return Ok(exceptions::abort(&request, 403, "Forbidden channel."));
    }
    let socket_id = input.get("socket_id").map(php::to_string).unwrap_or_default();
    let secret = crate::config::editor().reverb_app_secret.unwrap_or_default();
    let mut mac =
        <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("{socket_id}:{}", auth.channel).as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    Ok(php_json(
        200,
        &json!({ "auth": format!("{}:{signature}", crate::app::REVERB_APP_KEY) }),
    ))
}

/// `registerPushToken()`: the device's push token recorded for the login.
async fn register_push_token(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let input = input(&request);
    if let Err(errors) = validation::check(
        input.all(),
        &[
            ("token", "required|string|max:4096"),
            ("platform", "required|string|in:ios,android"),
            ("device_id", "nullable|string|max:128"),
            ("device_name", "nullable|string|max:250"),
        ],
        0,
    )
    .await?
    {
        return Ok(errors.response(&request));
    }
    let token = input.string("token").unwrap_or_default();
    let platform = input.string("platform").unwrap_or_default();
    let device_id = input
        .get("device_id")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let device_name = input
        .get("device_name")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let stamp = stamp(&GeneralSettings::load().await?.timezone());
    let tokens = db::table("push_device_tokens");
    let existing = tokens
        .clone()
        .filter(col("token").eq(token.as_str()))
        .value::<i64>("id")
        .await?;
    match existing {
        None => {
            tokens
                .insert(
                    Values::new()
                        .set("notifiable_type", auth.login.playlist.kind.morph())
                        .set("notifiable_id", auth.login.playlist.id)
                        .set("token", token)
                        .set("platform", platform)
                        .set("last_seen_at", stamp)
                        .set("playlist_auth_id", auth.playlist_auth_id)
                        .set("device_id", device_id)
                        .set("device_name", device_name)
                        .set("created_at", stamp)
                        .set("updated_at", stamp),
                )
                .await?;
        }
        Some(id) => {
            let mut changes = Values::new()
                .set("notifiable_type", auth.login.playlist.kind.morph())
                .set("notifiable_id", auth.login.playlist.id)
                .set("platform", platform)
                .set("last_seen_at", stamp)
                .set("playlist_auth_id", auth.playlist_auth_id);
            // Identity columns only change when the client sent them
            if let Some(device_id) = device_id {
                changes = changes.set("device_id", device_id);
            }
            if let Some(device_name) = device_name {
                changes = changes.set("device_name", device_name);
            }
            tokens
                .filter(col("id").eq(id))
                .update(changes.set("updated_at", stamp))
                .await?;
        }
    }
    Ok(php_json(200, &json!({ "ok": true })))
}

/// `unregisterPushToken()`.
async fn unregister_push_token(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let input = input(&request);
    if let Err(errors) = validation::check(input.all(), &[("token", "required|string|max:4096")], 0).await? {
        return Ok(errors.response(&request));
    }
    db::table("push_device_tokens")
        .filter(
            col("notifiable_type").eq(auth.login.playlist.kind.morph())
                & col("notifiable_id").eq(auth.login.playlist.id)
                & col("playlist_auth_id").eq(auth.playlist_auth_id)
                & col("token").eq(input.string("token").unwrap_or_default()),
        )
        .delete()
        .await?;
    Ok(php_json(200, &json!({ "ok": true })))
}

/// `stopPlayerStream()`: the stream the TV asked for stopped (by the id it asked for), when
/// that item belongs to the playlist.
async fn stop_player_stream(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let input = input(&request);
    if let Err(errors) = validation::check(
        input.all(),
        &[
            ("type", "required|string|in:live,vod,catchup,series"),
            ("stream_id", "required_unless:type,series|integer"),
            ("episode_id", "required_if:type,series|integer"),
            ("client_id", "required|string|max:128|regex:/^[\\w-]+$/"),
        ],
        0,
    )
    .await?
    {
        return Ok(errors.response(&request));
    }
    let is_series = input.get("type").and_then(Value::as_str) == Some("series");
    let (field, id) = if is_series {
        ("requested_episode_id", input.get("episode_id").map_or(0, php::int))
    } else {
        ("requested_channel_id", input.get("stream_id").map_or(0, php::int))
    };
    let belongs = if is_series {
        episode_belongs(&auth.login.playlist, id).await?
    } else {
        auth.login
            .channels()
            .await?
            .filter(col("channels.id").eq(id))
            .exists()
            .await?
    };
    if belongs {
        let client_id = input.string("client_id");
        crate::proxy::client::stop_by_metadata(field, &id.to_string(), false, client_id.as_deref()).await;
    }
    Ok(Response::new("").with_status(StatusCode::NO_CONTENT))
}

/// `$playlist->episodes()->whereKey($id)->exists()`: a standard playlist's own episodes, or a
/// merged playlist's sources'. Other kinds have no episodes relation.
async fn episode_belongs(playlist: &Playlist, id: i64) -> laravel::Result<bool> {
    let episodes = match playlist.kind {
        Kind::Standard => db::table("episodes").filter(col("episodes.playlist_id").eq(playlist.id)),
        Kind::Merged => db::table("episodes")
            .join("series", col("series.id").eq(col("episodes.series_id")))
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("episodes.playlist_id")),
            )
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(playlist.id) & merged_series_condition()),
        _ => return Ok(false),
    };
    episodes
        .filter(col("episodes.id").eq(id) & col("episodes.is_aio_failover_clone").eq(false))
        .exists()
        .await
}

/// `uploadLogs()`: the device's log kept (its newest ten).
async fn upload_logs(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    if let Some(response) = throttle(&request, 6, 1, "tv-logs").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(unauthorized(&request, &username, &password));
    };
    let input = input(&request);
    if let Err(errors) = validation::check(input.all(), &[("log", LOG_RULES)], 0).await? {
        return Ok(errors.response(&request));
    }
    let timezone = GeneralSettings::load().await?.timezone();
    if touch_device(&request, &auth, &timezone).await? {
        return Ok(exceptions::abort(&request, 403, "Device access revoked."));
    }
    let device_id = query(&request).get("device_id").map(php::to_string).unwrap_or_default();
    let device = db::table("tv_devices")
        .select(["id", "app_version"])
        .filter(col("device_id").eq(device_id))
        .first::<(i64, Option<String>)>()
        .await?;
    let Some((device_id, app_version)) = device else {
        return Ok(exceptions::abort(&request, 422, "Missing or unknown device_id."));
    };
    let log = input.string("log").unwrap_or_default();
    let stamp = stamp(&timezone);
    let logs = db::table("tv_device_logs");
    let id = logs
        .insert_get_id(
            Values::new()
                .set("tv_device_id", device_id)
                .set("app_version", app_version)
                .set("size_bytes", log.len() as i64)
                .set("content", log)
                .set("created_at", stamp)
                .set("updated_at", stamp),
            "id",
        )
        .await?;
    // `$device->logs()` is newest id first: everything past the kept ones goes
    let kept = logs
        .clone()
        .select(["id"])
        .filter(col("tv_device_id").eq(device_id))
        .order_by(col("id").desc())
        .limit(LOGS_KEPT as u64);
    logs.filter(col("tv_device_id").eq(device_id) & col("id").is_not_in(kept))
        .delete()
        .await?;
    Ok(php_json(200, &json!({ "ok": true, "id": id })))
}
