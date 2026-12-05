//! The m3u-proxy's API, as `M3uProxyService` calls it.

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::Value;

/// `M3uProxyService::$apiBaseUrl`: `M3U_PROXY_HOST` (without its trailing slash) and
/// `M3U_PROXY_PORT`. Guzzle sends a host without a scheme over http.
pub fn api_base_url() -> Option<String> {
    let editor = crate::config::editor();
    let mut base = editor
        .m3u_proxy_host
        .unwrap_or_else(|| "localhost".into())
        .trim_end_matches('/')
        .to_owned();
    if let Some(port) = editor.m3u_proxy_port.or_else(|| Some("8085".into())) {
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

/// `M3uProxyService::getPlaylistActiveStreamsCount()`: the playlist's active upstream
/// streams, or 0 when the proxy can't say.
pub async fn playlist_active_streams(uuid: &str) -> i64 {
    let Some(base) = api_base_url() else {
        return 0;
    };
    let mut request = client::get(format!("{base}/streams/by-metadata"))
        .timeout(5.seconds())
        .accept_json()
        .query([("field", "playlist_uuid"), ("value", uuid), ("active_only", "1")]);
    if let Some(token) = crate::config::editor()
        .m3u_proxy_token
        .filter(|token| !token.is_empty())
    {
        request = request.header("X-API-Token", token);
    }
    match request.await {
        Ok(response) if response.successful() => response
            .json::<Value>()
            .ok()
            .and_then(|data| data.get("total_matching").cloned())
            .filter(|total| !total.is_null())
            .map_or(0, |total| crate::support::json::int(&total)),
        Ok(response) => {
            tracing::warn!(
                "Failed to fetch playlist streams from m3u-proxy: HTTP {}",
                response.status().as_u16()
            );
            0
        }
        Err(_) => {
            tracing::warn!(playlist_uuid = uuid, "Failed to fetch playlist streams from m3u-proxy");
            0
        }
    }
}

/// `M3uProxyService::isChannelActive()`: whether a client is watching the channel through
/// the proxy, `false` when the proxy can't say.
pub async fn is_channel_active(channel_id: i64) -> bool {
    let Some(base) = api_base_url() else {
        return false;
    };
    let mut request = client::get(format!("{base}/streams/by-metadata"))
        .timeout(5.seconds())
        .accept_json()
        .query([("field", "type"), ("value", "channel"), ("active_only", "1")]);
    if let Some(token) = crate::config::editor()
        .m3u_proxy_token
        .filter(|token| !token.is_empty())
    {
        request = request.header("X-API-Token", token);
    }
    let Ok(response) = request.await else {
        tracing::warn!(channel_id, "Failed to check channel active status");
        return false;
    };
    if !response.successful() {
        return false;
    }
    let data = response.json::<Value>().unwrap_or(Value::Null);
    crate::playlist::output::items(data.get("matching_streams"))
        .iter()
        .any(|stream| {
            // `$stream['metadata']['id'] == $channel->id && $stream['client_count'] > 0`
            let matches_id = stream
                .get("metadata")
                .and_then(|metadata| metadata.get("id"))
                .filter(|id| !id.is_null())
                .is_some_and(|id| match id {
                    Value::Number(_) => crate::support::json::float(id) == channel_id as f64,
                    Value::String(text) => crate::support::numbers::numeric(text) == Some(channel_id as f64),
                    Value::Bool(flag) => *flag == (channel_id != 0),
                    _ => false,
                });
            matches_id && stream.get("client_count").map_or(0.0, crate::support::json::float) > 0.0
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
    let mut request = if stop {
        client::post(format!("{endpoint}/stop"))
    } else {
        client::delete(endpoint)
    }
    .timeout(10.seconds())
    .accept_json();
    if let Some(token) = crate::config::editor()
        .m3u_proxy_token
        .filter(|token| !token.is_empty())
    {
        request = request.header("X-API-Token", token);
    }
    match request.await {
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

/// `M3uProxyService::stopDvrBroadcast()`.
pub async fn stop_dvr_broadcast(network_id: &str) -> bool {
    dvr_broadcast(network_id, true).await
}

/// `M3uProxyService::cleanupDvrBroadcast()`.
pub async fn cleanup_dvr_broadcast(network_id: &str) -> bool {
    dvr_broadcast(network_id, false).await
}
