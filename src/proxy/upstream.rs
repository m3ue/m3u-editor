//! `resolveMediaServerUpstreamUrl()`: a URL pointing at one of this editor's own
//! key-hiding media proxy routes (`/media-server/...`, `/webdav-media/...`,
//! `/aiostreams-media/...`) resolved to the real upstream, so the m3u-proxy fetches the
//! server directly. The resolved URL carries credentials and is never shown to a client.

use std::sync::LazyLock;

use laravel::db::{self, col};
use regex::Regex;
use serde_json::{Value, json};

use super::media_server::Integration;
use super::streams::StreamRequest;
use crate::support::json as php;
use crate::support::php_cache;

/// `aioStreamsLiveCacheKey()`.
pub fn aiostreams_live_cache_key(integration_id: i64, token: &str) -> String {
    format!("aiostreams-live-proxy:{integration_id}:{token}")
}

/// The upstream URL and the headers it needs, or `None` when the URL isn't one of ours (or
/// can't be resolved). `owner` is the stream's owner, whose integrations alone resolve.
pub async fn resolve(
    url: &str,
    owner: Option<i64>,
    request: &StreamRequest,
) -> laravel::Result<Option<(String, Vec<Value>)>> {
    if url.is_empty() {
        return Ok(None);
    }
    let path = crate::support::php_url::path(url).unwrap_or("");

    static AIO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/aiostreams-media/(\d+)/(channel|episode|live)/([^/]+)/stream$").unwrap());
    static MEDIA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/media-server/(\d+)/stream/([^/.]+)\.([a-zA-Z0-9]+)$").unwrap());
    static WEBDAV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/webdav-media/(\d+)/stream/([^/]+)$").unwrap());

    if let Some(m) = AIO.captures(path) {
        let Some(integration) = owned_integration(url, &m[1], owner, &["proxy", "client_id"]).await? else {
            return Ok(None);
        };
        if !integration.enabled || integration.kind != "aiostreams" {
            return Ok(None);
        }
        let resolved = match &m[2] {
            kind @ ("channel" | "episode") => aio_item_data(kind, crate::support::numbers::int(&m[3]), integration.id)
                .await?
                .and_then(|data| resolved_url(&data)),
            _ => php_cache::get(&aiostreams_live_cache_key(integration.id, &m[3]))
                .await
                .and_then(|value| value.as_str().map(str::to_owned)),
        };
        let Some(resolved) = resolved.filter(|url| {
            crate::support::php_url::is_valid(url)
                && matches!(
                    crate::support::php_url::parts(url).scheme.as_deref(),
                    Some("http" | "https")
                )
        }) else {
            return Ok(None);
        };
        return Ok(Some((resolved, Vec::new())));
    }

    if let Some(m) = MEDIA.captures(path) {
        let Some(integration) = owned_integration(url, &m[1], owner, &[]).await? else {
            return Ok(None);
        };
        if !integration.enabled {
            return Ok(None);
        }
        let direct = integration.direct_stream_url(&request.input, &m[2], &m[3]).await;
        return Ok((!direct.is_empty()).then_some((direct, Vec::new())));
    }

    if let Some(m) = WEBDAV.captures(path) {
        let Some(integration) = owned_integration(url, &m[1], owner, &[]).await? else {
            return Ok(None);
        };
        if !integration.enabled || integration.kind != "webdav" || !integration.reachable_by_owner().await {
            return Ok(None);
        }
        let Some(file_path) = php_base64_decode(&m[2]).filter(|path| php::truthy(&Value::String(path.clone()))) else {
            return Ok(None);
        };
        let protocol = if integration.ssl { "https" } else { "http" };
        let host = integration.host.clone().unwrap_or_default();
        let mut base = format!("{protocol}://{host}");
        if let Some(port) = integration
            .port
            .filter(|port| *port != 0 && *port != 80 && *port != 443)
        {
            base.push_str(&format!(":{port}"));
        }
        let encoded = file_path
            .split('/')
            .map(crate::support::url::rawurlencode)
            .collect::<Vec<_>>()
            .join("/");
        let file_url = format!("{}/{}", base.trim_end_matches('/'), encoded.trim_start_matches('/'));
        let mut headers = Vec::new();
        if let (Some(user), Some(pass)) = (
            integration.webdav_username.clone().filter(|user| !user.is_empty()),
            integration.webdav_password.clone().filter(|pass| !pass.is_empty()),
        ) {
            let token = crate::support::hash::base64_encode(format!("{user}:{pass}").as_bytes());
            headers.push(json!({ "header": "Authorization", "value": format!("Basic {token}") }));
        }
        return Ok(Some((file_url, headers)));
    }

    Ok(None)
}

/// The integration a media proxy URL names, when this app signed the URL (as its route
/// requires) and the integration is the stream owner's. A URL typed into a channel otherwise
/// borrows another user's server credentials (GHSA-h853-4wfw-63wv).
async fn owned_integration(
    url: &str,
    id: &str,
    owner: Option<i64>,
    ignore: &[&str],
) -> laravel::Result<Option<Integration>> {
    let Some(owner) = owner else {
        return Ok(None);
    };
    if !crate::support::url::has_valid_relative_signature(url, ignore) {
        return Ok(None);
    }
    let integration = Integration::query().find(crate::support::numbers::int(id)).await?;
    Ok(integration.filter(|integration| integration.user_id == owner))
}

/// `...['aiostreams']['resolved_url']` of a decoded column.
fn resolved_url(data: &Value) -> Option<String> {
    let data = match data {
        Value::String(text) => serde_json::from_str(text).ok()?,
        other => other.clone(),
    };
    data.get("aiostreams")?.get("resolved_url")?.as_str().map(str::to_owned)
}

/// An AIOStreams item's stored stream data: a channel's `movie_data` or an episode's `info`,
/// when the item belongs to the integration (an episode through its series).
pub async fn aio_item_data(kind: &str, item_id: i64, integration_id: i64) -> laravel::Result<Option<Value>> {
    match kind {
        "channel" => {
            db::table("channels")
                .filter(col("id").eq(item_id) & col("aio_integration_id").eq(integration_id))
                .value::<Value>("movie_data")
                .await
        }
        "episode" => {
            let from_integration = db::table("series").filter(
                col("series.id").eq(col("episodes.series_id")) & col("series.aio_integration_id").eq(integration_id),
            );
            db::table("episodes")
                .filter(col("id").eq(item_id) & db::exists(from_integration))
                .value::<Value>("info")
                .await
        }
        _ => Ok(None),
    }
}

/// `base64_decode()` (non-strict), as text.
pub fn php_base64_decode(text: &str) -> Option<String> {
    String::from_utf8(crate::support::hash::base64_decode(text)).ok()
}
