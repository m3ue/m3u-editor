//! The m3u-proxy's API, as `M3uProxyService` calls it.

use laravel::http::client::{self, PendingRequest};
use laravel::time::ToSpan;
use serde_json::Value;

use crate::playlist::output::items;
use crate::support::json;

/// `M3uProxyService::$apiBaseUrl`: `M3U_PROXY_HOST` (without its trailing slash) and
/// `M3U_PROXY_PORT` when it's set. Guzzle sends a host without a scheme over http.
pub fn api_base_url() -> Option<String> {
    let editor = crate::config::editor();
    let mut base = editor
        .m3u_proxy_host
        .clone()
        .unwrap_or_else(|| "localhost".into())
        .trim_end_matches('/')
        .to_owned();
    // `if ($port = config('proxy.m3u_proxy_port'))`: an empty value adds no port
    if let Some(port) = editor
        .m3u_proxy_port()
        .filter(|port| crate::playlist::output::m3u::php_truthy(port))
    {
        base.push(':');
        base.push_str(&port);
    }
    if base.is_empty() {
        return None;
    }
    if !base.contains("://") {
        base = format!("http://{base}");
    }
    Some(base)
}

/// `M3uProxyService::$apiToken`.
pub fn api_token() -> Option<String> {
    crate::config::editor()
        .m3u_proxy_token
        .filter(|token| !token.is_empty())
}

/// A request to the API: JSON accepted, the token header when one is configured.
fn request(request: PendingRequest, seconds: i64) -> PendingRequest {
    let mut request = request.timeout(seconds.seconds()).accept_json();
    if let Some(token) = api_token() {
        request = request.header("X-API-Token", token);
    }
    request
}

fn endpoint(path: &str) -> Option<String> {
    api_base_url().map(|base| format!("{base}{path}"))
}

/// A GET's JSON body when the proxy answered 2xx.
async fn get_json(path: &str, query: &[(&str, &str)], seconds: i64) -> Option<Value> {
    let url = endpoint(path)?;
    let response = request(client::get(url), seconds).query(query).await.ok()?;
    if !response.successful() {
        return None;
    }
    Some(response.json::<Value>().unwrap_or(Value::Null))
}

/// What `fetchActiveStreams()` or `fetchActiveClients()` got from the proxy.
pub enum Listing {
    /// The answer's body as `$response->json() ?: []` holds it (any falsy value is `[]`).
    Body(Value),
    /// The call's `error` message.
    Failed(String),
}

/// `fetchActiveStreams()` (`/streams`) or `fetchActiveClients()` (`/clients`): two attempts
/// when the connection fails, within a 2 second connect and 3 second total timeout. `what`
/// names the listing in an unexpected error's message.
pub async fn listing(path: &str, what: &str) -> Listing {
    let Some(url) = endpoint(path) else {
        return Listing::Failed("M3U Proxy base URL is not configured".into());
    };
    let pending = request(client::get(url), 3)
        .configure_transport(|transport| transport.connect_timeout(std::time::Duration::from_secs(2)))
        .retry(2, 100.milliseconds())
        .retry_when(|error, _| matches!(error, client::Error::Connection(_)));
    match pending.await {
        Ok(response) => Listing::Body(without_callback_token(decoded_body(&response))),
        Err(client::Error::Status(response)) => {
            Listing::Failed(format!("M3U Proxy returned HTTP {}", response.status().as_u16()))
        }
        Err(client::Error::Connection(_)) => {
            Listing::Failed("M3U Proxy unreachable (timeout or connection refused)".into())
        }
        Err(error) => Listing::Failed(format!("Unexpected error fetching {what}: {error}")),
    }
}

/// The listing without the query of each stream's failover callback, which holds the shared
/// proxy token: these are shown to the streams' users.
fn without_callback_token(mut body: Value) -> Value {
    let streams = body.get_mut("streams").and_then(Value::as_array_mut);
    for stream in streams.into_iter().flatten() {
        if let Some(Value::String(url)) = stream.get_mut("failover_resolver_url")
            && let Some(query) = url.find('?')
        {
            url.truncate(query);
        }
    }
    body
}

/// The proxy's `/health`: its version, uptime and active stream and client counts, `None` when
/// it didn't answer 2xx within 3 seconds.
pub async fn health() -> Option<Value> {
    get_json("/health", &[], 3).await
}

/// `getProxyInfo()`: the proxy's `/info` (`$response->json() ?: []`), `None` when it didn't
/// answer 2xx.
pub async fn proxy_info() -> Option<Value> {
    let url = endpoint("/info")?;
    let response = request(client::get(url), 5).await.ok()?;
    response.successful().then(|| decoded_body(&response))
}

/// `$response->json() ?: []`, as PHP's arrays hold it.
fn decoded_body(response: &client::Response) -> Value {
    let value = serde_json::from_slice::<Value>(response.bytes()).unwrap_or(Value::Null);
    if json::truthy(&value) {
        json::decoded_as_array(value)
    } else {
        Value::Array(Vec::new())
    }
}

/// `GET /streams/by-metadata?field&value&active_only=1`: the matching streams, `None` when
/// the proxy can't say.
pub async fn streams_by_metadata(field: &str, value: &str) -> Option<Vec<Value>> {
    let data = get_json(
        "/streams/by-metadata",
        &[("field", field), ("value", value), ("active_only", "1")],
        5,
    )
    .await?;
    Some(items(data.get("matching_streams")))
}

/// `getActiveStreamsCountByMetadata()`: the matching streams (upstream connections), 0 when
/// the proxy can't say.
pub async fn count_by_metadata(field: &str, value: &str) -> i64 {
    let Some(data) = get_json(
        "/streams/by-metadata",
        &[("field", field), ("value", value), ("active_only", "1")],
        5,
    )
    .await
    else {
        return 0;
    };
    data.get("total_matching")
        .filter(|total| !total.is_null())
        .map_or(0, json::int)
}

/// `getActiveStreamsCountsBatch()`: each value's stream count (0 when missing or the proxy
/// can't say).
pub async fn counts_by_metadata(field: &str, values: &[String]) -> Vec<(String, i64)> {
    if values.is_empty() {
        return Vec::new();
    }
    let joined = values.join(",");
    let counts = get_json(
        "/streams/counts-by-metadata",
        &[("field", field), ("values", &joined), ("active_only", "1")],
        5,
    )
    .await
    .and_then(|data| data.get("counts").cloned())
    .unwrap_or(Value::Null);
    values
        .iter()
        .map(|value| (value.clone(), counts.get(value).map_or(0, json::int)))
        .collect()
}

/// `getActiveLiveChannelIds()` / `getActiveLiveEpisodeIds()`: the distinct channel (or
/// episode) ids streamed under the playlist, directly or through a wrapper.
pub async fn active_live_ids(playlist_uuid: &str, kind: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = Vec::new();
    let id_field = format!("{kind}_id");
    // Both lookups at once: they're independent, and this runs on every start on a capped
    // playlist (#1904)
    let (under, sourced) = laravel::task::join!(
        streams_by_metadata("playlist_uuid", playlist_uuid),
        streams_by_metadata("source_playlist_uuid", playlist_uuid),
    );
    for streams in [under, sourced].into_iter().flatten() {
        for stream in streams {
            let metadata = stream.get("metadata").cloned().unwrap_or(Value::Null);
            if metadata.get("type").and_then(Value::as_str) != Some(kind) {
                continue;
            }
            let id = metadata
                .get(&id_field)
                .filter(|id| !id.is_null())
                .or_else(|| metadata.get("id").filter(|id| !id.is_null()));
            if let Some(id) = id {
                let id = json::int(id);
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// One stream `getActiveLiveStreams()` lists.
#[derive(Debug, Clone)]
pub struct LiveStream {
    pub stream_id: String,
    pub created_at: Option<Value>,
    pub metadata: Value,
}

/// `getActiveLiveStreams()`: the proxy's active streams with clients.
pub async fn active_live_streams() -> Vec<LiveStream> {
    let Some(data) = get_json("/streams", &[], 5).await else {
        return Vec::new();
    };
    items(data.get("streams"))
        .into_iter()
        .filter(|stream| {
            stream.get("is_active").is_some_and(json::truthy) && stream.get("client_count").map_or(0, json::int) != 0
        })
        .map(|stream| LiveStream {
            stream_id: stream.get("stream_id").map(json::to_string).unwrap_or_default(),
            created_at: stream.get("created_at").filter(|value| !value.is_null()).cloned(),
            metadata: stream.get("metadata").cloned().unwrap_or(Value::Null),
        })
        .collect()
}

/// The ids of every stream the proxy has, `None` when it didn't answer, so a caller never takes
/// an unreachable proxy for an idle one.
pub async fn stream_ids() -> Option<Vec<String>> {
    let data = get_json("/streams", &[], 5).await?;
    Some(
        items(data.get("streams"))
            .iter()
            .filter_map(|stream| stream.get("stream_id").map(json::to_string))
            .filter(|id| !id.is_empty())
            .collect(),
    )
}

/// `streamExists()`: whether the proxy still has the stream.
pub async fn stream_exists(stream_id: &str) -> bool {
    let Some(url) = endpoint(&format!("/streams/{stream_id}")) else {
        return false;
    };
    match request(client::get(url), 5).await {
        Ok(response) => response.successful(),
        Err(_) => {
            tracing::warn!(stream_id, "Error checking proxy stream");
            false
        }
    }
}

/// `stopStream()`: whether the proxy stopped it.
pub async fn stop_stream(stream_id: &str) -> bool {
    let Some(url) = endpoint(&format!("/streams/{stream_id}")) else {
        tracing::warn!("M3U Proxy base URL not configured");
        return false;
    };
    match request(client::delete(url), 10).await {
        Ok(response) if response.successful() => true,
        Ok(response) => {
            tracing::warn!(stream_id, status = response.status().as_u16(), "Failed to stop stream");
            false
        }
        Err(_) => {
            tracing::error!(stream_id, "Error stopping stream");
            false
        }
    }
}

/// `invalidateMetadataCache()`: forgets the cached count for a field and value.
async fn invalidate_count(field: &str, value: &str) {
    crate::support::php_cache::forget_many(&[format!("m3u_proxy_active_count:{field}:{value}")]).await;
}

/// `stopStreamsByMetadata()` (as `stopStreamSafely()` calls it): the matching streams stopped
/// (`force` false keeps any with other clients, after dropping `client_id`'s).
pub async fn stop_by_metadata(field: &str, value: &str, force: bool, client_id: Option<&str>) {
    let mut query = vec![
        ("field", field.to_owned()),
        ("value", value.to_owned()),
        ("force", if force { "true" } else { "false" }.to_owned()),
    ];
    if let Some(client_id) = client_id {
        query.push(("client_id", client_id.to_owned()));
    }
    let query = query
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                crate::support::url::urlencode(name),
                crate::support::url::urlencode(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let Some(url) = endpoint(&format!("/streams/by-metadata?{query}")) else {
        return;
    };
    match request(client::delete(url), 5).await {
        Ok(response) if response.successful() => invalidate_count(field, value).await,
        Ok(response) => tracing::warn!(
            "Failed to stop streams by metadata: HTTP {}",
            response.status().as_u16()
        ),
        Err(_) => tracing::warn!(metadata_field = field, "Failed to stop streams by metadata"),
    }
}

/// `stopOldestStreamByMetadata()` (and `stopOldestPlaylistStream()`, its `playlist_uuid`
/// form): how many streams the proxy stopped.
pub async fn stop_oldest_by_metadata(field: &str, value: &str, exclude_channel_id: Option<i64>) -> i64 {
    let mut query = vec![("field", field.to_owned()), ("value", value.to_owned())];
    if let Some(exclude) = exclude_channel_id {
        query.push(("exclude_channel_id", exclude.to_string()));
    }
    let query = query
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                crate::support::url::urlencode(name),
                crate::support::url::urlencode(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let Some(url) = endpoint(&format!("/streams/oldest-by-metadata?{query}")) else {
        return 0;
    };
    let Ok(response) = request(client::delete(url), 5).await else {
        tracing::warn!(metadata_field = field, "Failed to stop oldest stream by metadata");
        return 0;
    };
    if !response.successful() {
        return 0;
    }
    let data = response.json::<Value>().unwrap_or(Value::Null);
    let deleted = data.get("deleted_count").map_or(0, json::int);
    if deleted > 0 {
        invalidate_count(field, value).await;
    }
    deleted
}

/// `POST /streams` or `POST /transcode` with the payload: the new stream's id.
pub async fn create(path: &str, payload: &Value) -> laravel::Result<String> {
    let url = endpoint(path).ok_or_else(|| laravel::Error::msg("M3U Proxy base URL is not configured"))?;
    let response = request(client::post(url), 10).json(payload).await?;
    if !response.successful() {
        let body = response.text().into_owned();
        return Err(laravel::Error::msg(format!("Failed to create stream: {body}")));
    }
    let data = response.json::<Value>().unwrap_or(Value::Null);
    match data.get("stream_id").filter(|id| !id.is_null()) {
        Some(id) => Ok(json::to_string(id)),
        None => Err(laravel::Error::msg("Stream ID not found in API response")),
    }
}

/// `M3uProxyService::getPlaylistActiveStreamsCount()`: the playlist's active upstream
/// streams, or 0 when the proxy can't say.
pub async fn playlist_active_streams(uuid: &str) -> i64 {
    count_by_metadata("playlist_uuid", uuid).await
}

/// `triggerFailover()`: whether the proxy switched the stream to its next source.
pub async fn trigger_failover(stream_id: &str) -> bool {
    let Some(url) = endpoint(&format!("/streams/{stream_id}/failover")) else {
        tracing::warn!("M3U Proxy base URL not configured");
        return false;
    };
    match request(client::post(url), 10).json(serde_json::json!([])).await {
        Ok(response) if response.successful() => true,
        Ok(response) => {
            tracing::warn!(
                stream_id,
                status = response.status().as_u16(),
                "Failed to trigger failover"
            );
            false
        }
        Err(_) => {
            tracing::error!(stream_id, "Error triggering failover");
            false
        }
    }
}

/// `triggerFailoverForChannel()`: the ids of the channel's streams the proxy switched, or
/// why it couldn't be asked.
pub async fn trigger_failover_for_channel(channel_id: i64, active_only: bool) -> Result<Vec<Value>, String> {
    let Some(url) = endpoint("/streams/by-metadata") else {
        return Err("M3U Proxy base URL not configured".into());
    };
    let mut query = vec![("field", "type"), ("value", "channel")];
    if active_only {
        query.push(("active_only", "1"));
    }
    let response = request(client::get(url), 5).query(&query).await.map_err(|error| {
        tracing::error!(channel_id, "Error triggering failover for channel");
        error.to_string()
    })?;
    if !response.successful() {
        return Err("Failed to fetch streams from proxy".into());
    }
    let data = response.json::<Value>().unwrap_or(Value::Null);
    // `($stream['metadata']['id'] ?? null) == $channelId`, then `pluck('stream_id')`
    let channel = Value::from(channel_id);
    let stream_ids: Vec<Value> = items(data.get("matching_streams"))
        .into_iter()
        .filter(|stream| {
            let id = stream.get("metadata").and_then(|metadata| metadata.get("id"));
            json::loose_eq(id.unwrap_or(&Value::Null), &channel)
        })
        .map(|stream| stream.get("stream_id").cloned().unwrap_or(Value::Null))
        .collect();
    let mut triggered = Vec::new();
    for stream_id in stream_ids {
        if trigger_failover(&json::to_string(&stream_id)).await {
            triggered.push(stream_id);
        }
    }
    Ok(triggered)
}

/// `M3uProxyService::isChannelActive()`: whether a client is watching the channel through
/// the proxy, `false` when the proxy can't say.
pub async fn is_channel_active(channel_id: i64) -> bool {
    let Some(streams) = streams_by_metadata("type", "channel").await else {
        return false;
    };
    streams.iter().any(|stream| {
        // `$stream['metadata']['id'] == $channel->id && $stream['client_count'] > 0`
        let matches_id = stream
            .get("metadata")
            .and_then(|metadata| metadata.get("id"))
            .filter(|id| !id.is_null())
            .is_some_and(|id| json::loose_eq(id, &Value::from(channel_id)));
        matches_id && stream.get("client_count").map_or(0.0, json::float) > 0.0
    })
}

/// A DVR broadcast request to the proxy (`stopDvrBroadcast()` posts to `/stop`,
/// `cleanupDvrBroadcast()` deletes the broadcast): whether the proxy took it.
async fn dvr_broadcast(network_id: &str, stop: bool) -> bool {
    let Some(base) = api_base_url() else {
        if stop {
            tracing::warn!("DVR stop: M3U Proxy base URL not configured");
        }
        return false;
    };
    let endpoint = format!("{base}/broadcast/{}", crate::support::url::rawurlencode(network_id));
    // `Http::post($url)` sends an empty JSON array
    let pending = if stop {
        request(client::post(format!("{endpoint}/stop")), 10).json(serde_json::json!([]))
    } else {
        request(client::delete(endpoint), 10)
    };
    match pending.await {
        Ok(response) if response.successful() => true,
        Ok(response) => {
            tracing::warn!(
                "Failed to {} DVR broadcast {network_id}: HTTP {}",
                if stop { "stop" } else { "clean up" },
                response.status().as_u16()
            );
            false
        }
        Err(error) => {
            tracing::warn!("DVR: Could not reach the proxy for broadcast {network_id}: {error}");
            false
        }
    }
}

/// `M3uProxyService::startDvrBroadcast()`'s request: the broadcast started under the network
/// id, or why not (a missing base URL, no connection, or the proxy's error).
pub async fn start_dvr_broadcast(network_id: &str, payload: &Value) -> Result<(), String> {
    let Some(endpoint) = endpoint(&format!(
        "/broadcast/{}/start",
        crate::support::url::rawurlencode(network_id)
    )) else {
        return Err("M3U Proxy base URL is not configured".into());
    };
    let failed = |response: &client::Response| {
        format!(
            "Proxy returned HTTP {} starting DVR broadcast: {}",
            response.status().as_u16(),
            String::from_utf8_lossy(response.bytes())
        )
    };
    match request(client::post(endpoint), 10).json(payload.clone()).await {
        Ok(response) if response.successful() => Ok(()),
        Ok(response) => Err(failed(&response)),
        Err(client::Error::Status(response)) => Err(failed(&response)),
        Err(error) => Err(error.to_string()),
    }
}

/// `activeBroadcastIds()`: the network ids of every broadcast the proxy knows about, `None`
/// when it can't be asked (so nothing is taken as missing).
pub async fn active_broadcast_ids() -> Option<Vec<String>> {
    let url = endpoint("/broadcast")?;
    let pending = request(client::get(url), 5)
        .configure_transport(|transport| transport.connect_timeout(std::time::Duration::from_secs(2)));
    let response = match pending.await {
        Ok(response) if response.successful() => response,
        Ok(_) | Err(client::Error::Status(_)) => return None,
        Err(error) => {
            tracing::warn!("Unable to list proxy broadcasts: {error}");
            return None;
        }
    };
    let body = response.json::<Value>().unwrap_or(Value::Null);
    Some(
        items(body.get("broadcasts"))
            .iter()
            .filter_map(|broadcast| broadcast.get("network_id"))
            .filter(|id| json::truthy(id))
            .map(json::to_string)
            .collect(),
    )
}

/// `M3uProxyService::stopDvrBroadcast()`.
pub async fn stop_dvr_broadcast(network_id: &str) -> bool {
    dvr_broadcast(network_id, true).await
}

/// `M3uProxyService::cleanupDvrBroadcast()`.
pub async fn cleanup_dvr_broadcast(network_id: &str) -> bool {
    dvr_broadcast(network_id, false).await
}

/// The method of a `proxyRequest()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// `m3u-proxy:register-webhook`: the editor's webhook registered for the client and stream
/// events unless the proxy already lists it, or, with `force`, removed and registered again.
/// Returns whether it registered it; fails when the proxy refused (or couldn't be reached). The
/// URL carries the proxy's token, so it's never logged.
pub async fn register_webhook(webhook_url: &str, force: bool) -> laravel::Result<bool> {
    let Some(webhooks) = endpoint("/webhooks") else {
        return Err(laravel::Error::msg("No proxy base URL for /webhooks"));
    };
    let listed = request(client::get(webhooks.clone()), 5).await?;
    if listed.successful() {
        let body = listed.json::<Value>().unwrap_or(Value::Null);
        let registered = body.get("webhooks").and_then(Value::as_array).is_some_and(|webhooks| {
            webhooks
                .iter()
                .any(|webhook| webhook.get("url").and_then(Value::as_str) == Some(webhook_url))
        });
        if registered && !force {
            return Ok(false);
        }
        if registered {
            // The proxy reads the URL from the query string (PHP sent it in the body, which the
            // proxy ignored, so its forced runs added a copy each time)
            let url = format!("{webhooks}?webhook_url={}", crate::support::url::urlencode(webhook_url));
            let removed = request(client::delete(url), 5).await;
            if !removed.is_ok_and(|response| response.successful()) {
                tracing::warn!("Failed to remove the existing m3u-proxy webhook, registering it again anyway");
            }
        }
    }
    let events = [
        "client_connected",
        "client_disconnected",
        "stream_started",
        "stream_stopped",
    ];
    let response = request(client::post(webhooks), 10)
        .json(serde_json::json!({
            "url": webhook_url,
            "events": events,
            "timeout": 5,
            "retry_attempts": 2,
        }))
        .await?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "Failed to register the m3u-proxy webhook (HTTP {})",
            response.status()
        )));
    }
    tracing::info!(events = ?events, status_code = response.status().as_u16(), "M3U Proxy webhook registered");
    Ok(true)
}

/// `M3uProxyService::proxyRequest()`: a request to the proxy's API with a 30 second timeout. A
/// POST without data sends PHP's empty JSON array. Fails when the proxy can't be reached (or no
/// base URL is configured, where PHP requests a relative URL).
pub async fn proxy_request(method: Method, path: &str, data: Option<&Value>) -> laravel::Result<client::Response> {
    let Some(url) = endpoint(path) else {
        return Err(laravel::Error::msg(format!("No proxy base URL for {path}")));
    };
    let pending = match method {
        Method::Get => request(client::get(url), 30),
        Method::Post => request(client::post(url), 30).json(data.cloned().unwrap_or_else(|| serde_json::json!([]))),
        Method::Delete => request(client::delete(url), 30),
    };
    Ok(pending.await?)
}

/// Why a call to the proxy didn't answer 2xx.
enum Failure {
    Status(u16),
    Connection(String),
}

/// A 2xx answer, else the status it answered or why it couldn't be reached.
fn answered(result: Result<client::Response, client::Error>) -> Result<client::Response, Failure> {
    match result {
        Ok(response) if response.successful() => Ok(response),
        Ok(response) => Err(Failure::Status(response.status().as_u16())),
        Err(client::Error::Status(response)) => Err(Failure::Status(response.status().as_u16())),
        Err(error) => Err(Failure::Connection(error.to_string())),
    }
}

/// What `testResolver()` found: whether the proxy reached the editor, its message, and the
/// URL it tried.
pub struct ResolverTest {
    pub success: bool,
    pub message: String,
    pub url_tested: Option<String>,
}

/// `testResolver($url)`: asks the proxy (`POST /test-connection`) to reach the editor's
/// health check at `url`.
pub async fn test_resolver(url: &str) -> ResolverTest {
    let failed = |message: String| ResolverTest {
        success: false,
        message,
        url_tested: None,
    };
    let Some(endpoint) = endpoint("/test-connection") else {
        return failed("M3U Proxy base URL is not configured".into());
    };
    let response = request(client::post(endpoint), 15)
        .json(serde_json::json!({"url": format!("{url}/up")}))
        .await;
    match answered(response) {
        Ok(response) => {
            let data = response.json::<Value>().unwrap_or(Value::Null);
            ResolverTest {
                success: data.get("success").is_some_and(json::truthy),
                message: data
                    .get("message")
                    .map_or_else(|| "Unknown response from proxy".into(), json::to_string),
                url_tested: data.get("url_tested").map(json::to_string),
            }
        }
        Err(Failure::Status(status)) => failed(format!("Proxy returned status {status}")),
        Err(Failure::Connection(error)) => {
            tracing::warn!("Failed to test resolver URL");
            failed(format!("Unable to connect to proxy: {error}"))
        }
    }
}

/// `validateCookiesFilePath($path)`: whether the proxy can read the cookies file at `path`
/// (`GET /validate-cookies-file`), and its message.
pub async fn validate_cookies_file(path: &str) -> (bool, String) {
    let Some(endpoint) = endpoint("/validate-cookies-file") else {
        return (false, "M3U Proxy base URL is not configured.".into());
    };
    let response = request(client::get(endpoint), 10).query([("path", path)]).await;
    match answered(response) {
        Ok(response) => {
            let data = response.json::<Value>().unwrap_or(Value::Null);
            (
                data.get("valid").is_some_and(json::truthy),
                data.get("message").map(json::to_string).unwrap_or_default(),
            )
        }
        Err(Failure::Status(_)) => (false, "Proxy returned an unexpected response.".into()),
        Err(Failure::Connection(error)) => (false, format!("Unable to reach proxy: {error}")),
    }
}

/// What `checkWebhook()` found: whether the proxy's webhooks reach the editor, and why not.
pub struct WebhookCheck {
    pub ok: bool,
    pub message: String,
}

/// `checkWebhook()`: the editor's webhook (`webhook_url`) is registered with the proxy
/// (registering it once if it isn't), and the proxy delivers a test event to it. The URL
/// carries the proxy's token, so it's never logged or shown.
pub async fn check_webhook(webhook_url: Option<&str>) -> WebhookCheck {
    use laravel::lang;
    let fail = |message: String| WebhookCheck { ok: false, message };
    let (Some(webhook_url), Some(webhooks)) = (webhook_url, endpoint("/webhooks")) else {
        return fail(lang::get!(
            "Set the Resolver URL under Settings > Proxy > Failover & Recovery, the address the proxy uses to reach M3U Editor. Webhooks are sent there."
        ));
    };
    let unreachable = || fail(lang::get!("M3U Editor could not reach the proxy."));

    let mut registered_once = false;
    loop {
        let listed = match answered(request(client::get(webhooks.clone()), 5).await) {
            Ok(response) => response,
            Err(Failure::Status(status)) => {
                return fail(lang::get!(
                    "The proxy answered HTTP :status when listing webhooks.",
                    status = status
                ));
            }
            Err(_) => return unreachable(),
        };
        let body = listed.json::<Value>().unwrap_or(Value::Null);
        let registered = body.get("webhooks").and_then(Value::as_array).is_some_and(|webhooks| {
            webhooks
                .iter()
                .any(|webhook| webhook.get("url").and_then(Value::as_str) == Some(webhook_url))
        });
        if registered {
            break;
        }
        if registered_once {
            return fail(lang::get!(
                "The webhook isn't registered with the proxy, and registering it failed. Check the proxy's logs."
            ));
        }
        // `Artisan::call('m3u-proxy:register-webhook')`, whose failure is only logged
        if let Err(error) = register_webhook(webhook_url, false).await {
            tracing::warn!("Failed to register the m3u-proxy webhook: {error}");
        }
        registered_once = true;
    }

    let test = request(client::post(format!("{webhooks}/test")), 20)
        .query([("webhook_url", webhook_url)])
        .await;
    match answered(test) {
        Ok(_) => WebhookCheck {
            ok: true,
            message: lang::get!("The proxy delivered a test event to M3U Editor."),
        },
        Err(Failure::Status(502)) => {
            let parts = crate::support::php_url::parts(webhook_url);
            let host = format!(
                "{}{}",
                parts.host.unwrap_or_default(),
                parts.port.map(|port| format!(":{port}")).unwrap_or_default()
            );
            fail(lang::get!(
                "The proxy couldn't deliver a test event to M3U Editor at :host. Check that the proxy can reach that address, and that both use the same API token.",
                host = host
            ))
        }
        Err(Failure::Status(status)) => fail(lang::get!(
            "The proxy answered HTTP :status when sending a test event.",
            status = status
        )),
        Err(_) => unreachable(),
    }
}
