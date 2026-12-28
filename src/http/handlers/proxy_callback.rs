//! The routes m3u-proxy calls back into (`M3uProxyApiController`): the failover resolver, its
//! webhooks and the network broadcast callback. Each takes the proxy's shared token
//! (`VerifyM3uProxyCallback`) and is throttled (`ThrottleM3uProxyCallback`).

use laravel::db::{self, col};
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use crate::http::exceptions;
use crate::http::input::Input;
use crate::http::response::php_json;
use crate::proxy::failover::{self, Lookup};
use crate::proxy::history::Recorder;
use crate::proxy::profiles::{self, PlaylistProfile};
use crate::support::hash;
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::xtream::features::php_env_truthy;

pub(super) fn routes(router: &mut Router) {
    router.post("/api/m3u-proxy/failover-resolver", failover_resolver);
    router.post("/api/m3u-proxy/webhooks", webhook);
    router.post("/api/m3u-proxy/broadcast/callback", broadcast_callback);
}

/// A callback route and its rate limit bucket.
#[derive(Clone, Copy)]
pub(super) enum Callback {
    Resolver,
    Webhook,
    Broadcast,
    Dvr,
}

impl Callback {
    fn name(self) -> &'static str {
        match self {
            Self::Resolver => "resolver",
            Self::Webhook => "webhook",
            Self::Broadcast => "broadcast",
            Self::Dvr => "dvr",
        }
    }

    /// `config('proxy.callback_rate_limits.{name}')`, validated as `AppServiceProvider` does.
    fn per_minute(self) -> i64 {
        let editor = crate::config::editor();
        let configured = match self {
            Self::Resolver => editor.m3u_proxy_callback_resolver_per_minute,
            Self::Webhook => editor.m3u_proxy_callback_webhook_per_minute,
            Self::Broadcast => editor.m3u_proxy_callback_broadcast_per_minute,
            Self::Dvr => editor.m3u_proxy_callback_dvr_per_minute,
        };
        // `filter_var($value, FILTER_VALIDATE_INT, [1..60000])` (an `env()` literal such as
        // `true` isn't an integer)
        configured
            .and_then(|value| value.trim().parse::<i64>().ok())
            .filter(|limit| (1..=60_000).contains(limit))
            .unwrap_or(120)
    }
}

/// `VerifyM3uProxyCallback` then `ThrottleM3uProxyCallback`: `None` lets the request through.
/// A throttled request gets the throttle's 429.
pub(super) async fn guard(request: &Request, callback: Callback) -> Option<Response> {
    let editor_config = crate::config::editor();
    match editor_config
        .m3u_proxy_token
        .filter(|token| !token.is_empty() && token != "(empty)")
    {
        None => {
            let bypass = editor_config
                .m3u_proxy_allow_unauthenticated_callbacks
                .as_deref()
                .is_some_and(php_env_truthy);
            if !bypass {
                tracing::warn!(
                    path = request.uri().path(),
                    "m3u-proxy callback: rejected - no M3U_PROXY_TOKEN configured and local bypass is disabled"
                );
                return Some(php_json(401, &json!({ "error": "Unauthorized" })));
            }
            tracing::warn!(
                path = request.uri().path(),
                "m3u-proxy callback: no proxy token configured - accepting under explicit local-development bypass"
            );
        }
        Some(token) => {
            let provided = request
                .header("x-api-token")
                .map(str::to_owned)
                .or_else(|| query_value(request, "api_token"))
                .unwrap_or_default();
            if !constant_time_eq(token.as_bytes(), provided.as_bytes()) {
                tracing::warn!(path = request.uri().path(), "m3u-proxy callback: unauthorized request");
                return Some(php_json(401, &json!({ "error": "Unauthorized" })));
            }
        }
    }

    let ip = request.ip().to_string();
    let isolated = editor_config
        .m3u_proxy_isolated_callback_rate_limits
        .as_deref()
        .is_some_and(|value| {
            matches!(
                value.trim().to_lowercase().as_str(),
                "1" | "true" | "(true)" | "on" | "yes"
            )
        });
    let (key, limit) = if isolated {
        let limiter = format!("m3u-proxy-callback-{}", callback.name());
        (
            hash::md5(&format!("{limiter}{}||{ip}", callback.name())),
            callback.per_minute(),
        )
    } else {
        // `ThrottleRequests::resolveRequestSignature()`: the route's (empty) domain and the IP
        (hash::sha1(&format!("|{ip}")), 120)
    };
    crate::http::middleware::throttle::throttle_key(request, &key, limit, 60).await
}

/// `hash_equals()`.
fn constant_time_eq(known: &[u8], user: &[u8]) -> bool {
    known.len() == user.len() && known.iter().zip(user).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// `$request->query($name)` as a string.
fn query_value(request: &Request, name: &str) -> Option<String> {
    let query = Input::new(request.uri().query().unwrap_or(""), None, &[], true);
    query.get(name).map(php::to_string)
}

fn input(request: &Request) -> Input {
    super::xtream::input(request)
}

/// `resolveFailoverUrl()`: the next failover for the proxy to try. Input the PHP method's
/// typed parameters reject is an uncaught `TypeError`, a 500.
async fn failover_resolver(request: Request) -> laravel::Result<Response> {
    if let Some(response) = guard(&request, Callback::Resolver).await {
        return Ok(response);
    }
    let input = input(&request);
    let metadata = input.get("metadata").cloned().unwrap_or(Value::Object(Map::new()));
    let meta = |key: &str| metadata.get(key).filter(|value| !value.is_null());
    let current_url = input.get("current_url").filter(|value| !value.is_null());
    let id = meta("id");
    if !id.is_some_and(php::truthy) || !current_url.is_some_and(php::truthy) {
        return Ok(php_json(
            400,
            &json!({ "next_url": null, "error": "Missing metadata id or current_url" }),
        ));
    }
    let kind = meta("type").map_or_else(|| "channel".to_owned(), php::to_string);
    let index = input.get("current_failover_index").filter(|value| !value.is_null());
    let (Some(id), Some(playlist_uuid), Some(current_url), Some(index)) = (
        id.and_then(int_param),
        meta("playlist_uuid").and_then(string_param),
        current_url.and_then(string_param),
        index.map_or(Some(0), int_param),
    ) else {
        return Ok(exceptions::server_error(&request));
    };
    let status_code = input.get("status_code").filter(|code| php::truthy(code)).map(php::int);
    // Streams opened before the stream metadata named its context fall back to `playlist_uuid`
    let context_uuid = meta("context_playlist_uuid")
        .and_then(string_param)
        .unwrap_or_else(|| playlist_uuid.clone());
    let source_uuid = meta("source_playlist_uuid").and_then(string_param);
    let lookup = Lookup {
        playlist_uuid: &playlist_uuid,
        context_uuid: &context_uuid,
        source_uuid: source_uuid.as_deref(),
        current_url: &current_url,
        index,
        status_code,
    };
    let result = if kind == "episode" {
        failover::resolve_episode(id, lookup).await
    } else {
        failover::resolve_channel(id, lookup).await
    };
    Ok(php_json(200, &result))
}

/// A value PHP coerces into an `int` parameter outside strict mode.
fn int_param(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|float| float.fract() == 0.0)
                .map(|float| float as i64)
        }),
        Value::String(text) => {
            let number = crate::support::numbers::numeric(text)?;
            (number.fract() == 0.0 && text.trim_end() == text).then_some(number as i64)
        }
        _ => None,
    }
}

/// A value PHP coerces into a `string` parameter outside strict mode.
fn string_param(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(php::to_string(value)),
        _ => None,
    }
}

/// `handleWebhook()`: provider profile connection tracking, watch history, and the active
/// stream count caches.
async fn webhook(request: Request) -> laravel::Result<Response> {
    if let Some(response) = guard(&request, Callback::Webhook).await {
        return Ok(response);
    }
    let input = input(&request);
    let event_type = input
        .get("event_type")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let stream_id = input
        .get("stream_id")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let data = match input.get("data") {
        Some(Value::Object(data)) => data.clone(),
        _ => Map::new(),
    };
    let metadata = match data.get("metadata") {
        Some(Value::Object(metadata)) => metadata.clone(),
        _ => Map::new(),
    };
    tracing::info!(
        event_type = event_type.as_deref(),
        stream_id = stream_id.as_deref(),
        "Received m3u-proxy webhook"
    );

    if let Some(profile_id) = metadata.get("provider_profile_id").filter(|value| !value.is_null()) {
        // The PHP method's `string` parameters reject a missing event type or stream id
        let (Some(event_type), Some(stream_id)) = (event_type.as_deref(), stream_id.as_deref()) else {
            return Ok(exceptions::server_error(&request));
        };
        track_profile_connection(event_type, stream_id, profile_id).await;
    }

    let settings = GeneralSettings::load().await?;
    Recorder::new(crate::http::root_url(&request), settings)
        .handle_webhook(event_type.as_deref(), stream_id.as_deref(), &data)
        .await;

    if matches!(
        event_type.as_deref(),
        Some("client_connected" | "client_disconnected" | "stream_started" | "stream_stopped")
    ) {
        invalidate_stream_caches(&data).await;
    }
    Ok(php_json(200, &json!({ "status": "ok" })))
}

/// `handleProfileConnectionTracking()`: a stopped stream frees its profile slot.
async fn track_profile_connection(event_type: &str, stream_id: &str, profile_id: &Value) {
    if !php::truthy(profile_id) {
        return;
    }
    let profile = match PlaylistProfile::query().find(php::int(profile_id)).await {
        Ok(profile) => profile,
        Err(error) => {
            tracing::error!(stream_id, event_type, error = %error, "Error handling profile connection tracking");
            return;
        }
    };
    let Some(profile) = profile else {
        tracing::warn!(stream_id, event_type, "Profile not found for connection tracking");
        return;
    };
    if event_type == "stream_stopped" {
        profiles::decrement_connections(&profile, stream_id).await;
    }
}

/// `invalidateStreamCaches()`: `M3uProxyService::invalidateMetadataCache()` for the stream's
/// playlist and type.
async fn invalidate_stream_caches(data: &Map<String, Value>) {
    let mut keys = Vec::new();
    if let Some(uuid) = data.get("playlist_uuid").filter(|value| !value.is_null()) {
        keys.push(format!("m3u_proxy_active_count:playlist_uuid:{}", php::to_string(uuid)));
    }
    if let (Some(kind), Some(_)) = (
        data.get("type").filter(|value| !value.is_null()),
        data.get("id").filter(|value| !value.is_null()),
    ) {
        keys.push(format!("m3u_proxy_active_count:type:{}", php::to_string(kind)));
    }
    if !keys.is_empty() {
        crate::support::php_cache::forget_many(&keys).await;
    }
    tracing::info!("Cache invalidated for m3u-proxy event");
}

/// `handleBroadcastCallback()`: a network broadcast's FFmpeg exited. The transition or
/// recovery (`network::broadcast`) is queued so a retry's backoff doesn't hold the proxy's
/// request open.
async fn broadcast_callback(request: Request) -> laravel::Result<Response> {
    if let Some(response) = guard(&request, Callback::Broadcast).await {
        return Ok(response);
    }
    let input = input(&request);
    let network_id = input.get("network_id").filter(|value| php::truthy(value));
    let event = input.get("event").filter(|value| !value.is_null()).map(php::to_string);
    let data = match input.get("data") {
        Some(Value::Object(data)) => Value::Object(data.clone()),
        _ => Value::Object(Map::new()),
    };
    tracing::info!(event = event.as_deref(), "Received broadcast callback from proxy");
    let Some(network_id) = network_id else {
        return Ok(php_json(400, &json!({ "error": "Missing network_id" })));
    };
    // `networks.uuid` is a Postgres uuid: an invalid one is a query error, as in PHP
    let network_uuid = php::to_string(network_id);
    let found = db::table("networks")
        .filter(col("uuid").eq(db::raw!("cast({network_uuid} as uuid)")))
        .value::<i64>("id")
        .await;
    let Ok(found) = found else {
        return Ok(exceptions::server_error(&request));
    };
    let Some(id) = found else {
        tracing::warn!("Broadcast callback for unknown network");
        return Ok(php_json(404, &json!({ "error": "Network not found" })));
    };
    match event.as_deref() {
        Some("programme_ended" | "broadcast_failed") => {
            crate::jobs::HandleNetworkBroadcastCallback {
                network_id: id,
                event: event.clone().unwrap_or_default(),
                data,
            }
            .dispatch()
            .await?;
        }
        _ => tracing::warn!(network_id = id, event = event.as_deref(), "Unknown broadcast event"),
    }
    Ok(php_json(200, &json!({ "status": "ok" })))
}
