//! `resolveMediaServerUpstreamUrl()`: a URL pointing at one of this editor's own
//! key-hiding media proxy routes (`/media-server/...`, `/webdav-media/...`,
//! `/aiostreams-media/...`) resolved to the real upstream, so the m3u-proxy fetches the
//! server directly. The resolved URL carries credentials and is never shown to a client.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::media_server::Integration;
use super::streams::StreamRequest;
use crate::playlist::output::channels::Sql;
use crate::support::json as php;
use crate::support::php_cache;

/// `aioStreamsLiveCacheKey()`.
pub fn aiostreams_live_cache_key(integration_id: i64, token: &str) -> String {
    format!("aiostreams-live-proxy:{integration_id}:{token}")
}

/// The upstream URL and the headers it needs, or `None` when the URL isn't one of ours (or
/// can't be resolved).
pub async fn resolve(url: &str, request: &StreamRequest) -> laravel::Result<Option<(String, Vec<Value>)>> {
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
        let Some(integration) = Integration::query().find(crate::support::numbers::int(&m[1])).await? else {
            return Ok(None);
        };
        if !integration.enabled || integration.kind != "aiostreams" {
            return Ok(None);
        }
        let resolved = match &m[2] {
            "channel" => {
                let mut sql = Sql::default();
                sql.push("select movie_data from channels where id = ")
                    .int(crate::support::numbers::int(&m[3]))
                    .push(" and aio_integration_id = ")
                    .int(integration.id)
                    .push(" limit 1");
                first_json(sql, "movie_data")
                    .await?
                    .and_then(|data| resolved_url(&data))
            }
            "episode" => {
                let mut sql = Sql::default();
                sql.push("select info from episodes where id = ")
                    .int(crate::support::numbers::int(&m[3]))
                    .push(" and exists (select 1 from series where series.id = episodes.series_id and series.aio_integration_id = ")
                    .int(integration.id)
                    .push(") limit 1");
                first_json(sql, "info").await?.and_then(|data| resolved_url(&data))
            }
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
        let Some(integration) = Integration::query().find(crate::support::numbers::int(&m[1])).await? else {
            return Ok(None);
        };
        if !integration.enabled {
            return Ok(None);
        }
        let direct = integration.direct_stream_url(&request.input, &m[2], &m[3]).await;
        return Ok((!direct.is_empty()).then_some((direct, Vec::new())));
    }

    if let Some(m) = WEBDAV.captures(path) {
        let Some(integration) = Integration::query().find(crate::support::numbers::int(&m[1])).await? else {
            return Ok(None);
        };
        if !integration.enabled || integration.kind != "webdav" {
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

/// `...['aiostreams']['resolved_url']` of a decoded column.
fn resolved_url(data: &Value) -> Option<String> {
    let data = match data {
        Value::String(text) => serde_json::from_str(text).ok()?,
        other => other.clone(),
    };
    data.get("aiostreams")?.get("resolved_url")?.as_str().map(str::to_owned)
}

async fn first_json(sql: Sql, column: &str) -> laravel::Result<Option<Value>> {
    use laravel::db::sqlx::Row as _;
    let rows = sql.fetch_all().await?;
    Ok(rows
        .first()
        .and_then(|row| row.try_get::<Option<Value>, _>(column).ok().flatten()))
}

/// `base64_decode()` (non-strict): characters outside the alphabet are skipped.
pub fn php_base64_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    String::from_utf8(bytes).ok()
}
