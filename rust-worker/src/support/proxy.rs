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
