//! Device pairing for the TV app (`DeviceAuthorizationController`: a code to show, then polls
//! until an admin approves it) and the Radarr/Sonarr webhook (`ArrWebhookController`) that
//! keeps the download queue the editor shows.

use laravel::broadcast;
use laravel::db::sqlx::Row as _;
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::response::{editor, php_json};
use super::throttle::throttle;
use crate::models::{ArrIntegration, PlaylistAuth};
use crate::playlist::output::channels::Sql;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// `CODE_TTL_MINUTES`.
const CODE_TTL_SECONDS: i64 = 600;
const USER_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const DEVICE_CODE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

pub(super) fn routes(router: &mut Router) {
    router.post("/api/device/code", request_code);
    router.post("/api/device/token", poll);
    router.post(
        "/api/webhooks/arr/{secret}",
        |Params(secret): Params<String>, request: Request| arr_webhook(request, secret),
    );
}

/// `TvDeviceResource::isDevicePairingEnabled()`.
fn pairing_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("device_pairing_enabled", true) && settings.bool("app_output_enabled", true)
}

/// A wall-clock `timestamp` column value for `now()` (to the second).
fn stamp(at: laravel::time::Timestamp) -> String {
    app_time::to_second(at)
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// `DeviceCodeGeneratorService::randomString()`: uniform picks from the alphabet, drawn from
/// the framework's uniform letters and digits (draws past the alphabet's size are skipped).
fn random_string(alphabet: &[u8], length: usize) -> String {
    const SOURCE: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut picked = String::with_capacity(length);
    while picked.len() < length {
        for byte in laravel::str::random(length * 2).bytes() {
            let index = SOURCE.iter().position(|source| *source == byte).unwrap_or(usize::MAX);
            if index < alphabet.len() && picked.len() < length {
                picked.push(alphabet[index] as char);
            }
        }
    }
    picked
}

/// A code no pairing row has yet (`generateUserCode()` / `generateDeviceCode()`).
async fn unique_code(column: &str, generate: impl Fn() -> String) -> laravel::Result<String> {
    for _ in 0..10 {
        let code = generate();
        let mut sql = Sql::default();
        sql.push(&format!("select 1 from device_authorizations where {column} = "))
            .text(code.clone())
            .push(" limit 1");
        if sql.fetch_all().await?.is_empty() {
            return Ok(code);
        }
    }
    Err(laravel::Error::msg("Unable to generate a unique device pairing code."))
}

/// `requestCode()`: a new pairing, its codes and where to approve it.
async fn request_code(request: Request) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 20, 1, "device-code").await {
        return Ok(response);
    }
    let settings = GeneralSettings::load().await?;
    if !pairing_enabled(&settings) {
        return Ok(editor(&request));
    }
    let timezone = settings.timezone();
    let device_code = unique_code("device_code", || random_string(DEVICE_CODE_ALPHABET, 64)).await?;
    let user_code = unique_code("user_code", || {
        format!(
            "{}-{}",
            random_string(USER_CODE_ALPHABET, 4),
            random_string(USER_CODE_ALPHABET, 4)
        )
    })
    .await?;
    let now = app_time::now(&timezone);
    let expires = app_time::to_second(now).as_second() + CODE_TTL_SECONDS;
    let expires_at = laravel::time::Timestamp::from_second(expires).unwrap_or(now);
    let mut sql = Sql::default();
    sql.push("insert into device_authorizations (device_code, user_code, status, requested_ip, interval_seconds, expires_at, poll_attempts, updated_at, created_at) values (")
        .text(device_code.clone())
        .push(", ")
        .text(user_code.clone())
        .push(", 'pending', ")
        .text(request.ip().to_string())
        .push(", 5, cast(")
        .text(stamp(expires_at))
        .push(" as timestamp), 0, cast(")
        .text(stamp(now))
        .push(" as timestamp), cast(")
        .text(stamp(now))
        .push(" as timestamp))");
    sql.fetch_all().await?;
    // `now()->diffInSeconds($deviceAuth->expires_at)`: a float, from the stored second
    let instant = app_time::instant();
    let expires_instant = app_time::from_wall_clock(expires_at, &timezone);
    let remaining = (expires_instant.as_millisecond() - instant.as_millisecond()) as f64 / 1000.0;
    let root_url = super::root_url(&request);
    Ok(php_json(
        200,
        &json!({
            "device_code": device_code,
            "user_code": user_code,
            "verification_uri": format!("{root_url}/pdt?code={}", crate::support::url::urlencode(&user_code)),
            "interval": 5,
            "expires_in": remaining,
        }),
    ))
}

/// `poll()`: the pairing's status, and once approved the granted credentials (handed out once).
async fn poll(request: Request) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 60, 1, "device-token").await {
        return Ok(response);
    }
    let settings = GeneralSettings::load().await?;
    if !pairing_enabled(&settings) {
        return Ok(editor(&request));
    }
    let input = super::xtream::input(&request);
    let Some(Value::String(device_code)) = input.get("device_code").filter(|code| php::filled(code)) else {
        return Ok(editor(&request));
    };
    let timezone = settings.timezone();
    let mut sql = Sql::default();
    sql.push(
        "select id, status, playlist_auth_id, playlist_auth_ids::text as playlist_auth_ids, poll_attempts, \
         last_polled_at, interval_seconds, expires_at, consumed_at from device_authorizations where device_code = ",
    )
    .text(device_code.clone())
    .push(" limit 1");
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(php_json(200, &json!({ "status": "pending" })));
    };
    let id: i64 = row.try_get("id")?;
    let status: String = row.try_get("status")?;
    let expires_at = crate::playlist::output::channels::wall_clock(row, "expires_at")?;
    let consumed = crate::playlist::output::channels::wall_clock(row, "consumed_at")?.is_some();
    let last_polled = crate::playlist::output::channels::wall_clock(row, "last_polled_at")?;
    let interval: i16 = row.try_get("interval_seconds")?;
    let now = app_time::now(&timezone);

    let delete = || async {
        let mut sql = Sql::default();
        sql.push("delete from device_authorizations where id = ").int(id);
        sql.fetch_all().await.map(|_| ())
    };
    if expires_at.is_none_or(|expires| now >= expires) {
        delete().await?;
        return Ok(php_json(200, &json!({ "status": "expired" })));
    }
    if status == "denied" {
        delete().await?;
        return Ok(php_json(200, &json!({ "status": "denied" })));
    }
    if status == "approved" && !consumed {
        let ids_text: Option<String> = row.try_get("playlist_auth_ids")?;
        let single: Option<i64> = row.try_get("playlist_auth_id")?;
        let auths = granted_auths(ids_text.as_deref(), single).await?;
        if auths.is_empty() {
            delete().await?;
            return Ok(php_json(200, &json!({ "status": "expired" })));
        }
        delete().await?;
        let primary = &auths[0];
        let playlists: Vec<Value> = auths
            .iter()
            .map(|auth| json!({ "name": auth.name, "username": auth.username, "password": auth.password }))
            .collect();
        return Ok(php_json(
            200,
            &json!({
                "status": "approved",
                "username": primary.username,
                "password": primary.password,
                "playlists": playlists,
            }),
        ));
    }

    // Still pending: a poll faster than the interval slows the device down
    let paced_too_fast = last_polled.is_some_and(|polled| now.as_second() - polled.as_second() < i64::from(interval));
    let interval = if paced_too_fast { interval + 5 } else { interval };
    let mut update = Sql::default();
    update
        .push("update device_authorizations set poll_attempts = poll_attempts + 1, last_polled_at = cast(")
        .text(stamp(now))
        .push(" as timestamp), interval_seconds = ")
        .int(i64::from(interval))
        .push(", updated_at = cast(")
        .text(stamp(now))
        .push(" as timestamp) where id = ")
        .int(id);
    update.fetch_all().await?;
    let status = if paced_too_fast { "slow_down" } else { "pending" };
    Ok(php_json(200, &json!({ "status": status, "interval": interval })))
}

/// `grantedPlaylistAuths()`: the granted logins in the admin's order (the single legacy id
/// when there's no list), missing ones skipped.
async fn granted_auths(ids_text: Option<&str>, single: Option<i64>) -> laravel::Result<Vec<PlaylistAuth>> {
    let listed = ids_text
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(php::truthy);
    let candidates: Vec<Value> = match listed {
        Some(Value::Array(ids)) => ids,
        Some(Value::Object(ids)) => ids.into_values().collect(),
        Some(other) => vec![other],
        None => vec![single.map_or(Value::Null, Value::from)],
    };
    let mut ids: Vec<i64> = Vec::new();
    for id in candidates.iter().filter(|id| php::truthy(id)).map(php::int) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut auths = Vec::new();
    for id in ids {
        if let Some(auth) = PlaylistAuth::query().find(id).await? {
            auths.push(auth);
        }
    }
    Ok(auths)
}

/// `ArrWebhookController::receive()`: the queue event recorded, and the editor's queue view
/// told to refresh.
async fn arr_webhook(request: Request, secret: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 120, 1, "arr-webhook").await {
        return Ok(response);
    }
    let mut sql = Sql::default();
    sql.push("select id from arr_integrations where webhook_secret = ")
        .text(secret)
        .push(" limit 1");
    let rows = sql.fetch_all().await?;
    let Some(id) = rows.first().map(|row| row.try_get::<i64, _>("id")).transpose()? else {
        return Ok(editor(&request));
    };
    let Some(integration) = ArrIntegration::query().find(id).await? else {
        return Ok(editor(&request));
    };
    let input = super::xtream::input(&request);
    let event_type = input
        .get("eventType")
        .cloned()
        .unwrap_or_else(|| Value::String("Unknown".into()));
    if event_type.as_str() == Some("Test") {
        return Ok(Response::new("").with_status(StatusCode::NO_CONTENT));
    }
    let timezone = GeneralSettings::load().await?.timezone();
    if let Some(event_type) = event_type.as_str()
        && let Err(error) = process_event(&integration, event_type, input.all(), &timezone).await
    {
        tracing::warn!(integration_id = integration.id, event_type, error = %error, "ArrWebhook: failed to process event");
    }
    let user_id = integration.user_id.unwrap_or(0);
    if let Err(error) = broadcast::private(format!("arr-queue.{user_id}"))
        .send_now("queue.updated", json!([]))
        .await
    {
        tracing::warn!("Failed to broadcast the Arr queue update: {error}");
    }
    Ok(Response::new("").with_status(StatusCode::NO_CONTENT))
}

/// A queue event's columns, as `updateOrCreate()` writes them.
struct EventValues {
    external_id: Option<String>,
    title: String,
    event_type: &'static str,
    status: &'static str,
    quality: Option<Option<String>>,
    release_title: Option<Option<String>>,
    size: Option<i64>,
    progress: Option<i64>,
}

async fn process_event(
    integration: &ArrIntegration,
    event_type: &str,
    payload: &Map<String, Value>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let get = |path: &[&str]| -> Option<Value> {
        let mut value = payload.get(path[0])?;
        for key in &path[1..] {
            value = value.get(key)?;
        }
        (!value.is_null()).then(|| value.clone())
    };
    let title = if integration.is_radarr() {
        get(&["movie", "title"]).or_else(|| get(&["remoteMovie", "title"]))
    } else {
        get(&["series", "title"])
    }
    .map(|title| php::to_string(&title));
    let external_id = if integration.is_radarr() {
        get(&["movie", "tmdbId"])
    } else {
        get(&["series", "tvdbId"])
    }
    .map(|id| php::to_string(&id));
    let download_id = get(&["downloadId"]).map(|id| php::to_string(&id));
    // `! $title` and `if ($externalId)`: PHP's falsy strings ("" and "0") count as missing
    let truthy = |value: &String| !value.is_empty() && value != "0";
    let Some(title) = title.filter(truthy) else {
        return Ok(());
    };
    match event_type {
        "MovieAdded" | "SeriesAdd" => {
            let Some(external) = external_id.clone().filter(truthy) else {
                return Ok(());
            };
            let key = vec![("external_id", Some(external.clone())), ("download_id", None)];
            upsert_event(
                integration,
                &key,
                EventValues {
                    external_id: Some(external),
                    title,
                    event_type: if integration.is_radarr() {
                        "MovieAdded"
                    } else {
                        "SeriesAdd"
                    },
                    status: "monitored",
                    quality: Some(None),
                    release_title: Some(None),
                    size: Some(0),
                    progress: Some(0),
                },
                timezone,
            )
            .await
        }
        "Grab" => {
            let release = |path: &[&str]| -> Option<Value> {
                let mut full = vec!["release"];
                full.extend_from_slice(path);
                get(&full)
            };
            let quality = release(&["quality", "quality", "name"])
                .or_else(|| release(&["qualityVersion"]))
                .map(|quality| php::to_string(&quality));
            let release_title = release(&["releaseTitle"]).map(|title| php::to_string(&title));
            let size = release(&["size"]).map_or(0, |size| php::int(&size));
            if let Some(external) = external_id.as_ref().filter(|id| truthy(id)) {
                let mut sql = Sql::default();
                sql.push("delete from arr_queue_events where arr_integration_id = ")
                    .int(integration.id)
                    .push(" and external_id = ")
                    .text(external.clone())
                    .push(" and status = 'monitored'");
                sql.fetch_all().await?;
            }
            upsert_event(
                integration,
                &[("download_id", download_id)],
                EventValues {
                    external_id,
                    title,
                    event_type: "Grab",
                    status: "grabbing",
                    quality: Some(quality),
                    release_title: Some(release_title),
                    size: Some(size),
                    progress: Some(0),
                },
                timezone,
            )
            .await
        }
        "Download" | "ManualInteractionRequired" => {
            let key: Vec<(&str, Option<String>)> = match download_id.as_ref().filter(|id| truthy(id)) {
                Some(id) => vec![("download_id", Some(id.clone()))],
                None => vec![("external_id", external_id.clone())],
            };
            let values = if event_type == "Download" {
                let file = if integration.is_radarr() {
                    "movieFile"
                } else {
                    "episodeFile"
                };
                EventValues {
                    external_id,
                    title,
                    event_type: "Download",
                    status: "imported",
                    quality: Some(get(&[file, "quality", "quality", "name"]).map(|quality| php::to_string(&quality))),
                    release_title: None,
                    size: Some(0),
                    progress: Some(100),
                }
            } else {
                EventValues {
                    external_id,
                    title,
                    event_type: "ManualInteractionRequired",
                    status: "manual_required",
                    quality: None,
                    release_title: None,
                    size: None,
                    progress: None,
                }
            };
            upsert_event(integration, &key, values, timezone).await
        }
        _ => Ok(()),
    }
}

/// `ArrQueueEvent::updateOrCreate()`: the row matching the key updated (only when a value
/// changed, as Eloquent saves), else a new one with the key and the values.
async fn upsert_event(
    integration: &ArrIntegration,
    key: &[(&str, Option<String>)],
    values: EventValues,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let now = stamp(app_time::now(timezone));
    let mut lookup = Sql::default();
    lookup
        .push("select id from arr_queue_events where arr_integration_id = ")
        .int(integration.id);
    for (column, value) in key {
        lookup.push(&format!(" and {column} "));
        match value {
            Some(value) => {
                lookup.push("= ").text(value.clone());
            }
            None => {
                lookup.push("is null");
            }
        }
    }
    lookup.push(" limit 1");
    let existing = lookup
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<i64, _>("id"))
        .transpose()?;

    // The columns `updateOrCreate()` sets, beyond the key
    let mut columns: Vec<(&str, Option<String>)> = vec![
        ("user_id", Some(integration.user_id.unwrap_or(0).to_string())),
        ("external_id", values.external_id),
        ("title", Some(values.title)),
        ("event_type", Some(values.event_type.to_owned())),
        ("status", Some(values.status.to_owned())),
    ];
    if let Some(quality) = values.quality {
        columns.push(("quality", quality));
    }
    if let Some(release_title) = values.release_title {
        columns.push(("release_title", release_title));
    }
    if let Some(size) = values.size {
        columns.push(("size", Some(size.to_string())));
    }
    if let Some(progress) = values.progress {
        columns.push(("progress", Some(progress.to_string())));
    }
    columns.push(("last_event_at", Some(now.clone())));
    let cast = |column: &str| match column {
        "user_id" | "size" | "progress" => "bigint",
        "last_event_at" => "timestamp",
        _ => "varchar",
    };

    let mut sql = Sql::default();
    match existing {
        Some(id) => {
            sql.push("update arr_queue_events set ");
            for (column, value) in &columns {
                sql.push(&format!("{column} = "));
                match value {
                    Some(value) => {
                        sql.push("cast(")
                            .text(value.clone())
                            .push(&format!(" as {}), ", cast(column)));
                    }
                    None => {
                        sql.push("null, ");
                    }
                }
            }
            sql.push("updated_at = cast(")
                .text(now)
                .push(" as timestamp) where id = ")
                .int(id)
                .push(" and (false");
            for (column, value) in &columns {
                sql.push(&format!(" or {column} is distinct from "));
                match value {
                    Some(value) => {
                        sql.push("cast(")
                            .text(value.clone())
                            .push(&format!(" as {})", cast(column)));
                    }
                    None => {
                        sql.push("null");
                    }
                }
            }
            sql.push(")");
        }
        None => {
            let mut all: Vec<(&str, Option<String>)> = vec![("arr_integration_id", Some(integration.id.to_string()))];
            all.extend(key.iter().cloned());
            for (column, value) in columns {
                if let Some(existing) = all.iter_mut().find(|(name, _)| *name == column) {
                    existing.1 = value;
                } else {
                    all.push((column, value));
                }
            }
            if !all.iter().any(|(column, _)| *column == "size") {
                all.push(("size", Some("0".into())));
            }
            if !all.iter().any(|(column, _)| *column == "progress") {
                all.push(("progress", Some("0".into())));
            }
            sql.push("insert into arr_queue_events (");
            for (column, _) in &all {
                sql.push(column).push(", ");
            }
            sql.push("updated_at, created_at) values (");
            for (column, value) in &all {
                let cast = match *column {
                    "arr_integration_id" => "bigint",
                    other => cast(other),
                };
                match value {
                    Some(value) => {
                        sql.push("cast(").text(value.clone()).push(&format!(" as {cast}), "));
                    }
                    None => {
                        sql.push("null, ");
                    }
                }
            }
            sql.push("cast(")
                .text(now.clone())
                .push(" as timestamp), cast(")
                .text(now)
                .push(" as timestamp))");
        }
    }
    sql.fetch_all().await?;
    Ok(())
}
