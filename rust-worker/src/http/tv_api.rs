//! `TvApiController`: the M3U TV app's own API under `/api/tv/{username}/{password}/`, for any
//! playlist login: notifications (and the device registry the poll keeps), read receipts,
//! Reverb channel auth, push tokens, stopping its player stream, and log uploads.

use hmac::{Hmac, KeyInit, Mac};
use laravel::db::sqlx::Row as _;
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::input::Input;
use super::response::{editor, php_json};
use super::throttle::throttle;
use crate::playlist::output::channels::{self, Sql};
use crate::playlist::output::{Kind, Playlist};
use crate::support::eloquent::{self, Cast, Shape};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use crate::xtream::login::{self, AuthMethod};
use crate::xtream::validation::{Rule, failing_fields};

/// `TvDeviceLog::MAX_BYTES` and `KEEP_PER_DEVICE`.
const LOG_MAX_BYTES: f64 = 1_048_576.0;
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

/// `resolveAuth()`: the login's playlist, whether it's an admin's own, its Playlist Auth, and
/// its private Reverb channel.
struct Auth {
    playlist: Playlist,
    is_admin: bool,
    playlist_auth_id: Option<i64>,
    channel: String,
}

async fn resolve_auth(username: &str, password: &str) -> laravel::Result<Option<Auth>> {
    if username.is_empty() || password.is_empty() {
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
        playlist: login.playlist,
        is_admin,
        playlist_auth_id,
        channel,
    }))
}

async fn user_is_admin(user_id: i64) -> laravel::Result<bool> {
    let mut sql = Sql::default();
    sql.push("select is_admin from users where id = ").int(user_id);
    let rows = sql.fetch_all().await?;
    Ok(rows
        .first()
        .map(|row| row.try_get::<Option<bool>, _>("is_admin"))
        .transpose()?
        .flatten()
        .unwrap_or(false))
}

fn input(request: &Request) -> Input {
    super::xtream::input(request)
}

fn query(request: &Request) -> Map<String, Value> {
    crate::http::input::parse_str(request.uri().query().unwrap_or(""))
}

/// `scopeToNotifiable()`: the playlist's notifications, and an alias's target playlist's
/// broadcast ones.
async fn push_notifiable_scope(sql: &mut Sql, playlist: &Playlist) -> laravel::Result<()> {
    sql.push("((notifiable_type = ")
        .text(playlist.kind.morph())
        .push(" and notifiable_id = ")
        .int(playlist.id)
        .push(")");
    if playlist.kind == Kind::Alias
        && let Some(target) = crate::xtream::features::effective_playlist(playlist).await?
    {
        sql.push(" or (notifiable_type = ")
            .text(target.kind.morph())
            .push(" and notifiable_id = ")
            .int(target.id)
            .push(" and playlist_auth_id is null and admin_only = ")
            .bool(false)
            .push(")");
    }
    sql.push(")");
    Ok(())
}

/// `notifications()`: the login's unread notifications (newest 50), the configured channels,
/// whether the device was revoked, and how to reach Reverb.
async fn notifications(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(editor(&request));
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let input = input(&request);

    let mut sql = Sql::default();
    sql.push("select row_to_json(t)::text as row from tv_notifications t where ");
    push_notifiable_scope(&mut sql, &auth.playlist).await?;
    if !auth.is_admin {
        sql.push(" and admin_only = ").bool(false);
    }
    match auth.playlist_auth_id {
        None => {
            sql.push(" and playlist_auth_id is null and read_at is null");
        }
        Some(id) => {
            sql.push(" and ((playlist_auth_id = ")
                .int(id)
                .push(" and read_at is null) or (playlist_auth_id is null and not exists (select * from tv_notification_reads where t.id = tv_notification_reads.tv_notification_id and playlist_auth_id = ")
                .int(id)
                .push(")))");
        }
    }
    if input.filled("channels") {
        let channels: Vec<String> = match input.get("channels") {
            Some(Value::Array(items)) => items.iter().map(php::to_string).collect(),
            Some(Value::Object(items)) => items.values().map(php::to_string).collect(),
            Some(value) => vec![php::to_string(value)],
            None => Vec::new(),
        };
        sql.push(" and channel in (");
        for (index, channel) in channels.iter().enumerate() {
            if index > 0 {
                sql.push(", ");
            }
            sql.text(channel.clone());
        }
        sql.push(")");
    }
    sql.push(" order by created_at desc limit 50");
    let mut notifications = Vec::new();
    for row in sql.fetch_all().await? {
        let text: String = row.try_get("row")?;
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
            "notifiable_id": auth.playlist.id,
            "notifiable_type": auth.playlist.kind.morph(),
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
    let scheme_and_host = super::scheme_and_host(request);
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
    let mut sql = Sql::default();
    sql.push(
        "select notifiable_type, notifiable_id, playlist_auth_id, device_name, platform, app_version, last_seen_at, revoked_at \
         from tv_devices where device_id = ",
    )
    .text(device_id.clone())
    .push(" limit 1");
    let rows = sql.fetch_all().await?;
    let existing = rows.first();
    if let Some(row) = existing
        && channels::wall_clock(row, "revoked_at")?.is_some()
    {
        return Ok(true);
    }
    let device_name = limited(query.get("device_name"), 250);
    let platform = limited(query.get("platform"), 30);
    let app_version = limited(query.get("app_version"), 30);
    let now = app_time::to_second(app_time::now(timezone));

    if let Some(row) = existing {
        let last_seen: Option<Timestamp> = channels::wall_clock(row, "last_seen_at")?;
        let stale = last_seen.is_none_or(|seen| seen.as_second() < now.as_second() - 300);
        let text = |column: &str| -> laravel::Result<String> {
            Ok(row.try_get::<Option<String>, _>(column)?.unwrap_or_default())
        };
        let int = |column: &str| -> laravel::Result<String> {
            Ok(row
                .try_get::<Option<i64>, _>(column)?
                .map(|id| id.to_string())
                .unwrap_or_default())
        };
        let unchanged = text("notifiable_type")? == auth.playlist.kind.morph()
            && int("notifiable_id")? == auth.playlist.id.to_string()
            && int("playlist_auth_id")? == auth.playlist_auth_id.map(|id| id.to_string()).unwrap_or_default()
            && text("device_name")? == device_name.clone().unwrap_or_default()
            && text("platform")? == platform.clone().unwrap_or_default()
            && text("app_version")? == app_version.clone().unwrap_or_default();
        if !stale && unchanged {
            return Ok(false);
        }
    }
    // `upsert()`: insert, or update everything but `created_at` on the device id
    let stamp = now
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut upsert = Sql::default();
    upsert
        .push("insert into tv_devices (notifiable_type, notifiable_id, playlist_auth_id, device_name, platform, app_version, last_ip, device_id, last_seen_at, created_at, updated_at) values (")
        .text(auth.playlist.kind.morph())
        .push(", ")
        .int(auth.playlist.id)
        .push(", ");
    push_optional_int(&mut upsert, auth.playlist_auth_id);
    upsert.push(", ");
    push_optional_text(&mut upsert, device_name);
    upsert.push(", ");
    push_optional_text(&mut upsert, platform);
    upsert.push(", ");
    push_optional_text(&mut upsert, app_version);
    upsert
        .push(", ")
        .text(request.ip().to_string())
        .push(", ")
        .text(device_id)
        .push(", cast(")
        .text(stamp.clone())
        .push(" as timestamp), cast(")
        .text(stamp.clone())
        .push(" as timestamp), cast(")
        .text(stamp)
        .push(
            " as timestamp)) on conflict (device_id) do update set notifiable_type = excluded.notifiable_type, \
             notifiable_id = excluded.notifiable_id, playlist_auth_id = excluded.playlist_auth_id, \
             device_name = excluded.device_name, platform = excluded.platform, app_version = excluded.app_version, \
             last_ip = excluded.last_ip, last_seen_at = excluded.last_seen_at, updated_at = excluded.updated_at",
        );
    upsert.fetch_all().await?;
    Ok(false)
}

fn push_optional_int(sql: &mut Sql, value: Option<i64>) {
    match value {
        Some(value) => sql.int(value),
        None => sql.push("null"),
    };
}

fn push_optional_text(sql: &mut Sql, value: Option<String>) {
    match value {
        Some(value) => sql.text(value),
        None => sql.push("null"),
    };
}

/// `markRead()`: the login's own notification marked read, or a broadcast one recorded as
/// read for its Playlist Auth.
async fn mark_read(request: Request, username: String, password: String, id: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(editor(&request));
    };
    // `tv_notifications.id` is a Postgres uuid: anything else fails the query, as in PHP
    let mut sql = Sql::default();
    sql.push("select id::text as id, playlist_auth_id from tv_notifications where id = cast(")
        .text(id)
        .push(" as uuid) and ");
    push_notifiable_scope(&mut sql, &auth.playlist).await?;
    if !auth.is_admin {
        sql.push(" and admin_only = ").bool(false);
    }
    match auth.playlist_auth_id {
        None => {
            sql.push(" and playlist_auth_id is null");
        }
        Some(id) => {
            sql.push(" and (playlist_auth_id = ")
                .int(id)
                .push(" or playlist_auth_id is null)");
        }
    }
    sql.push(" limit 1");
    let Ok(rows) = sql.fetch_all().await else {
        return Ok(editor(&request));
    };
    let Some(row) = rows.first() else {
        return Ok(editor(&request));
    };
    let notification_id: String = row.try_get("id")?;
    let owner: Option<i64> = row.try_get("playlist_auth_id")?;
    let timezone = GeneralSettings::load().await?.timezone();
    let stamp = app_time::to_second(app_time::now(&timezone))
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    match (auth.playlist_auth_id, owner) {
        (Some(auth_id), None) => {
            // `firstOrCreate()`
            let mut insert = Sql::default();
            insert
                .push("insert into tv_notification_reads (tv_notification_id, playlist_auth_id, read_at) select cast(")
                .text(notification_id.clone())
                .push(" as uuid), ")
                .int(auth_id)
                .push(", cast(")
                .text(stamp)
                .push(" as timestamp) where not exists (select 1 from tv_notification_reads where tv_notification_id = cast(")
                .text(notification_id)
                .push(" as uuid) and playlist_auth_id = ")
                .int(auth_id)
                .push(")");
            insert.fetch_all().await?;
        }
        _ => {
            let mut update = Sql::default();
            update
                .push("update tv_notifications set read_at = cast(")
                .text(stamp.clone())
                .push(" as timestamp), updated_at = cast(")
                .text(stamp)
                .push(" as timestamp) where id = cast(")
                .text(notification_id)
                .push(" as uuid)");
            update.fetch_all().await?;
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
        return Ok(editor(&request));
    };
    let input = input(&request);
    let channel_name = input
        .get("channel_name")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    if channel_name.as_deref() != Some(auth.channel.as_str()) {
        return Ok(editor(&request));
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
        return Ok(editor(&request));
    };
    let input = input(&request);
    let failing = failing_fields(
        &input,
        &[
            ("token", &[Rule::Required, Rule::String, Rule::Max(4096.0)]),
            (
                "platform",
                &[Rule::Required, Rule::String, Rule::In(&["ios", "android"])],
            ),
            ("device_id", &[Rule::Nullable, Rule::String, Rule::Max(128.0)]),
            ("device_name", &[Rule::Nullable, Rule::String, Rule::Max(250.0)]),
        ],
    );
    if !failing.is_empty() {
        return Ok(editor(&request));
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
    let timezone = GeneralSettings::load().await?.timezone();
    let stamp = app_time::to_second(app_time::now(&timezone))
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();

    let mut lookup = Sql::default();
    lookup
        .push("select id from push_device_tokens where token = ")
        .text(token.clone())
        .push(" limit 1");
    let existing = lookup
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<i64, _>("id"))
        .transpose()?;
    let mut sql = Sql::default();
    match existing {
        None => {
            sql.push("insert into push_device_tokens (notifiable_type, notifiable_id, token, platform, last_seen_at, playlist_auth_id, device_id, device_name, created_at, updated_at) values (")
                .text(auth.playlist.kind.morph())
                .push(", ")
                .int(auth.playlist.id)
                .push(", ")
                .text(token)
                .push(", ")
                .text(platform)
                .push(", cast(")
                .text(stamp.clone())
                .push(" as timestamp), ");
            push_optional_int(&mut sql, auth.playlist_auth_id);
            sql.push(", ");
            push_optional_text(&mut sql, device_id);
            sql.push(", ");
            push_optional_text(&mut sql, device_name);
            sql.push(", cast(")
                .text(stamp.clone())
                .push(" as timestamp), cast(")
                .text(stamp)
                .push(" as timestamp))");
        }
        Some(id) => {
            sql.push("update push_device_tokens set notifiable_type = ")
                .text(auth.playlist.kind.morph())
                .push(", notifiable_id = ")
                .int(auth.playlist.id)
                .push(", platform = ")
                .text(platform)
                .push(", last_seen_at = cast(")
                .text(stamp.clone())
                .push(" as timestamp), playlist_auth_id = ");
            push_optional_int(&mut sql, auth.playlist_auth_id);
            // Identity columns only change when the client sent them
            if let Some(device_id) = device_id {
                sql.push(", device_id = ").text(device_id);
            }
            if let Some(device_name) = device_name {
                sql.push(", device_name = ").text(device_name);
            }
            sql.push(", updated_at = cast(")
                .text(stamp)
                .push(" as timestamp) where id = ")
                .int(id);
        }
    }
    sql.fetch_all().await?;
    Ok(php_json(200, &json!({ "ok": true })))
}

/// `unregisterPushToken()`.
async fn unregister_push_token(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(editor(&request));
    };
    let input = input(&request);
    if !failing_fields(&input, &[("token", &[Rule::Required, Rule::String, Rule::Max(4096.0)])]).is_empty() {
        return Ok(editor(&request));
    }
    let mut sql = Sql::default();
    sql.push("delete from push_device_tokens where notifiable_type = ")
        .text(auth.playlist.kind.morph())
        .push(" and notifiable_id = ")
        .int(auth.playlist.id)
        .push(" and playlist_auth_id ");
    match auth.playlist_auth_id {
        Some(id) => {
            sql.push("= ").int(id);
        }
        None => {
            sql.push("is null");
        }
    }
    sql.push(" and token = ")
        .text(input.string("token").unwrap_or_default());
    sql.fetch_all().await?;
    Ok(php_json(200, &json!({ "ok": true })))
}

/// `stopPlayerStream()`: the stream the TV asked for stopped (by the id it asked for), when
/// that item belongs to the playlist.
async fn stop_player_stream(request: Request, username: String, password: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "tv-api").await {
        return Ok(response);
    }
    let Some(auth) = resolve_auth(&username, &password).await? else {
        return Ok(editor(&request));
    };
    let input = input(&request);
    let is_series = input.get("type").and_then(Value::as_str) == Some("series");
    let mut rules: Vec<(&str, &[Rule])> = vec![
        (
            "type",
            &[
                Rule::Required,
                Rule::String,
                Rule::In(&["live", "vod", "catchup", "series"]),
            ],
        ),
        (
            "client_id",
            &[
                Rule::Required,
                Rule::String,
                Rule::Max(128.0),
                Rule::Regex("/^[\\w-]+$/"),
            ],
        ),
    ];
    if is_series {
        rules.push(("stream_id", &[Rule::Integer]));
        rules.push(("episode_id", &[Rule::Required, Rule::Integer]));
    } else {
        rules.push(("stream_id", &[Rule::Required, Rule::Integer]));
        rules.push(("episode_id", &[Rule::Integer]));
    }
    if !failing_fields(&input, &rules).is_empty() {
        return Ok(editor(&request));
    }
    let (field, id) = if is_series {
        ("requested_episode_id", input.get("episode_id").map_or(0, php::int))
    } else {
        ("requested_channel_id", input.get("stream_id").map_or(0, php::int))
    };
    let belongs = if is_series {
        episode_belongs(&auth.playlist, id).await?
    } else {
        let mut sql = channels::relation_query(&auth.playlist, &|sql: &mut Sql| {
            sql.push(" and \"channels\".\"id\" = ").int(id);
        })
        .await?;
        sql.push(" limit 1");
        !sql.fetch_all().await?.is_empty()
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
    let mut sql = Sql::default();
    match playlist.kind {
        Kind::Standard => {
            sql.push("select 1 from episodes where playlist_id = ")
                .int(playlist.id)
                .push(" and id = ")
                .int(id);
        }
        Kind::Merged => {
            sql.push(
                "select 1 from episodes inner join merged_playlist_playlist on merged_playlist_playlist.playlist_id = episodes.playlist_id \
                 where merged_playlist_playlist.merged_playlist_id = ",
            )
            .int(playlist.id)
            .push(" and episodes.id = ")
            .int(id);
        }
        _ => return Ok(false),
    }
    sql.push(" and is_aio_failover_clone = ").bool(false).push(" limit 1");
    Ok(!sql.fetch_all().await?.is_empty())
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
        return Ok(editor(&request));
    };
    let input = input(&request);
    if !failing_fields(
        &input,
        &[("log", &[Rule::Required, Rule::String, Rule::Max(LOG_MAX_BYTES)])],
    )
    .is_empty()
    {
        return Ok(editor(&request));
    }
    let timezone = GeneralSettings::load().await?.timezone();
    if touch_device(&request, &auth, &timezone).await? {
        return Ok(editor(&request));
    }
    let device_id = query(&request).get("device_id").map(php::to_string).unwrap_or_default();
    let mut lookup = Sql::default();
    lookup
        .push("select id, app_version from tv_devices where device_id = ")
        .text(device_id)
        .push(" limit 1");
    let rows = lookup.fetch_all().await?;
    let Some(device) = rows.first() else {
        return Ok(editor(&request));
    };
    let device_id: i64 = device.try_get("id")?;
    let app_version: Option<String> = device.try_get("app_version")?;
    let log = input.string("log").unwrap_or_default();
    let stamp = app_time::to_second(app_time::now(&timezone))
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut insert = Sql::default();
    insert
        .push("insert into tv_device_logs (tv_device_id, app_version, size_bytes, content, created_at, updated_at) values (")
        .int(device_id)
        .push(", ");
    push_optional_text(&mut insert, app_version);
    insert
        .push(", ")
        .int(log.len() as i64)
        .push(", ")
        .text(log)
        .push(", cast(")
        .text(stamp.clone())
        .push(" as timestamp), cast(")
        .text(stamp)
        .push(" as timestamp)) returning id");
    let id: i64 = insert
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get("id"))
        .transpose()?
        .unwrap_or(0);
    // `$device->logs()` is newest id first: everything past the kept ones goes
    let mut stale = Sql::default();
    stale
        .push("delete from tv_device_logs where tv_device_id = ")
        .int(device_id)
        .push(" and id not in (select id from tv_device_logs where tv_device_id = ")
        .int(device_id)
        .push(&format!(" order by id desc limit {LOGS_KEPT})"));
    stale.fetch_all().await?;
    Ok(php_json(200, &json!({ "ok": true, "id": id })))
}
