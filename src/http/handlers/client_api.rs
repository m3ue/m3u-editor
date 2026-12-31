//! Device pairing for the TV app (`DeviceAuthorizationController`: a code to show, then polls
//! until an admin approves it) and the Radarr/Sonarr webhook (`ArrWebhookController`) that
//! keeps the download queue the editor shows.

use laravel::broadcast;
use laravel::db::{self, Expr, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::http::access::{self, OpenTo};
use crate::http::exceptions;
use crate::http::middleware::throttle::throttle;
use crate::http::response::php_json;
use crate::models::{ArrIntegration, PlaylistAuth};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// `CODE_TTL_MINUTES`.
const CODE_TTL_SECONDS: i64 = 600;
const USER_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const DEVICE_CODE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

pub(super) fn routes(router: &mut Router) {
    router.open_to(access::public()).group(|router| {
        router.post("/api/device/code", request_code);
        router.post("/api/device/token", poll);
    });
    router
        .post(
            "/api/webhooks/arr/{secret}",
            |Params(secret): Params<String>, request: Request| arr_webhook(request, secret),
        )
        .open_to(access::address());
}

/// `TvDeviceResource::isDevicePairingEnabled()`.
fn pairing_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("device_pairing_enabled", true) && settings.bool("app_output_enabled", true)
}

/// A wall-clock `timestamp` column value for `now()` (to the second).
fn stamp(at: Timestamp) -> DateTime {
    app_time::to_second(at).to_zoned_datetime(TimeZone::UTC).datetime()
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
        let taken = db::table("device_authorizations")
            .filter(col(column).eq(code.as_str()))
            .exists()
            .await?;
        if !taken {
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
        return Ok(exceptions::abort(&request, 404, ""));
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
    let expires_at = Timestamp::from_second(expires).unwrap_or(now);
    db::table("device_authorizations")
        .insert(
            Values::new()
                .set("device_code", device_code.as_str())
                .set("user_code", user_code.as_str())
                .set("status", "pending")
                .set("requested_ip", request.ip().to_string())
                .set("interval_seconds", 5)
                .set("expires_at", stamp(expires_at))
                .set("poll_attempts", 0)
                .set("updated_at", stamp(now))
                .set("created_at", stamp(now)),
        )
        .await?;
    // `now()->diffInSeconds($deviceAuth->expires_at)`: a float, from the stored second
    let instant = app_time::instant();
    let expires_instant = app_time::from_wall_clock(expires_at, &timezone);
    let remaining = (expires_instant.as_millisecond() - instant.as_millisecond()) as f64 / 1000.0;
    let root_url = crate::http::root_url(&request);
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
        return Ok(exceptions::abort(&request, 404, ""));
    }
    let input = super::xtream::input(&request);
    if let Err(errors) = crate::http::validation::check(input.all(), &[("device_code", "required|string")], 0).await? {
        return Ok(errors.response(&request));
    }
    let Some(Value::String(device_code)) = input.get("device_code") else {
        return Ok(exceptions::server_error(&request));
    };
    let timezone = settings.timezone();
    let pairings = db::table("device_authorizations");
    let pairing = pairings
        .clone()
        .select([
            "id",
            "status",
            "playlist_auth_id",
            "playlist_auth_ids",
            "last_polled_at",
            "interval_seconds",
            "expires_at",
            "consumed_at",
        ])
        .filter(col("device_code").eq(device_code.as_str()))
        .first::<Pairing>()
        .await?;
    let Some(Pairing {
        id,
        status,
        playlist_auth_id,
        playlist_auth_ids,
        last_polled_at: last_polled,
        interval_seconds: interval,
        expires_at,
        consumed_at,
    }) = pairing
    else {
        return Ok(php_json(200, &json!({ "status": "pending" })));
    };
    let consumed = consumed_at.is_some();
    let now = app_time::now(&timezone);

    let this = pairings.filter(col("id").eq(id));
    let delete = || async { this.delete().await.map(|_| ()) };
    if expires_at.is_none_or(|expires| now >= expires) {
        delete().await?;
        return Ok(php_json(200, &json!({ "status": "expired" })));
    }
    if status == "denied" {
        delete().await?;
        return Ok(php_json(200, &json!({ "status": "denied" })));
    }
    if status == "approved" && !consumed {
        let auths = granted_auths(playlist_auth_ids, playlist_auth_id).await?;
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
    this.update(
        Values::new()
            .set("poll_attempts", col("poll_attempts") + 1)
            .set("last_polled_at", stamp(now))
            .set("interval_seconds", interval)
            .set("updated_at", stamp(now)),
    )
    .await?;
    let status = if paced_too_fast { "slow_down" } else { "pending" };
    Ok(php_json(200, &json!({ "status": status, "interval": interval })))
}

/// A pairing as `poll()` reads it. The times are wall-clock `timestamp` columns.
#[derive(db::FromRow)]
struct Pairing {
    id: i64,
    status: String,
    playlist_auth_id: Option<i64>,
    playlist_auth_ids: Option<Value>,
    last_polled_at: Option<Timestamp>,
    interval_seconds: i16,
    expires_at: Option<Timestamp>,
    consumed_at: Option<Timestamp>,
}

/// `grantedPlaylistAuths()`: the granted logins in the admin's order (the single legacy id
/// when there's no list), missing ones skipped.
async fn granted_auths(listed: Option<Value>, single: Option<i64>) -> laravel::Result<Vec<PlaylistAuth>> {
    let listed = listed.filter(php::truthy);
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
    let integration = ArrIntegration::query()
        .filter(col("webhook_secret").eq(secret.as_str()))
        .first()
        .await?;
    // The route's `{integration:webhook_secret}` binding
    let Some(integration) = integration else {
        return Ok(exceptions::model_not_found(&request, "ArrIntegration", &[&secret]));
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
        .send_now("queue.updated", json!({}))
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
                db::table("arr_queue_events")
                    .filter(
                        col("arr_integration_id").eq(integration.id)
                            & col("external_id").eq(external.as_str())
                            & col("status").eq("monitored"),
                    )
                    .delete()
                    .await?;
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
    let events = db::table("arr_queue_events");
    let mut matching = events.clone().filter(col("arr_integration_id").eq(integration.id));
    for (column, value) in key {
        matching = matching.filter(col(column).eq(value.clone()));
    }
    let existing = matching.value::<i64>("id").await?;

    // The columns `updateOrCreate()` sets, beyond the key
    let mut columns: Vec<(&str, Expr)> = vec![
        ("user_id", db::expr(integration.user_id.unwrap_or(0))),
        ("external_id", db::expr(values.external_id)),
        ("title", db::expr(values.title)),
        ("event_type", db::expr(values.event_type)),
        ("status", db::expr(values.status)),
    ];
    if let Some(quality) = values.quality {
        columns.push(("quality", db::expr(quality)));
    }
    if let Some(release_title) = values.release_title {
        columns.push(("release_title", db::expr(release_title)));
    }
    if let Some(size) = values.size {
        columns.push(("size", db::expr(size)));
    }
    if let Some(progress) = values.progress {
        columns.push(("progress", db::expr(progress)));
    }
    columns.push(("last_event_at", db::expr(now)));

    match existing {
        Some(id) => {
            // Eloquent saves only a changed model
            let changed = db::any(
                columns
                    .iter()
                    .map(|(column, value)| col(column).is_distinct_from(value.clone())),
            );
            let mut changes = Values::new();
            for (column, value) in columns {
                changes = changes.set(column, value);
            }
            events
                .filter(col("id").eq(id) & changed)
                .update(changes.set("updated_at", now))
                .await?;
        }
        None => {
            let mut row = Values::new().set("arr_integration_id", integration.id);
            for (column, value) in key {
                if !columns.iter().any(|(name, _)| name == column) {
                    row = row.set(column, value.clone());
                }
            }
            let has = |name: &str| columns.iter().any(|(column, _)| *column == name);
            let (has_size, has_progress) = (has("size"), has("progress"));
            for (column, value) in columns {
                row = row.set(column, value);
            }
            if !has_size {
                row = row.set("size", 0_i64);
            }
            if !has_progress {
                row = row.set("progress", 0_i64);
            }
            events.insert(row.set("updated_at", now).set("created_at", now)).await?;
        }
    }
    Ok(())
}
