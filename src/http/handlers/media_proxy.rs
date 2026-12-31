//! The media proxy routes (`MediaServerProxyController`): signed, never-expiring URLs that
//! stream a media server item, a local or WebDAV file, or an AIOStreams resolved URL without
//! showing the client the server's credentials. Images are `images.rs`.

use std::sync::LazyLock;

use futures_util::StreamExt as _;
use laravel::http::client;
use laravel::http::{HeaderValue, Streamed, header};
use laravel::prelude::*;
use laravel::time::ToSpan;
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use crate::http::exceptions;
use crate::http::response::php_json;
use crate::proxy::media_server::Integration;
use crate::proxy::upstream::{aio_item_data, aiostreams_live_cache_key, php_base64_decode};
use crate::support::{json as php, network_guard, numbers, php_cache};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/media-server/{integration}/stream/{segment}",
        |Params((integration, segment)): Params<(String, String)>, request: Request| {
            media_stream(request, integration, segment)
        },
    );
    router.get(
        "/local-media/{integration}/stream/{item}",
        |Params((integration, item)): Params<(String, String)>, request: Request| {
            local_media(request, integration, item)
        },
    );
    router.get(
        "/webdav-media/{integration}/stream/{item}",
        |Params((integration, item)): Params<(String, String)>, request: Request| {
            webdav_media(request, integration, item)
        },
    );
    router.get(
        "/aiostreams-media/{integration}/{kind}/{item}/stream",
        |Params((integration, kind, item)): Params<(String, String, String)>, request: Request| {
            aiostreams_media(request, integration, kind, item)
        },
    );
}

/// `int $integrationId`: a route value PHP can't make an int is a TypeError (the editor's
/// error page).
fn int_param(value: &str) -> Option<i64> {
    numbers::numeric(value)
        .filter(|number| number.fract() == 0.0)
        .map(|number| number as i64)
}

/// The signature and URL version checks every route runs first: the response to send
/// instead, if any.
fn rejected(request: &Request, ignore: &[&str]) -> Option<Response> {
    if !valid_relative(request, ignore) {
        return Some(exceptions::invalid_signature(request));
    }
    let requested = request
        .uri()
        .query()
        .map(crate::http::input::parse_str)
        .and_then(|query| query.get("v").map(php::int))
        .unwrap_or(0);
    let current = crate::config::editor().media_server_url_version();
    if requested != current {
        tracing::warn!(requested, current, "Media server proxy URL rejected - stale version");
        return Some(error(
            403,
            "This URL is no longer valid. Please re-sync to generate a new one.",
        ));
    }
    None
}

/// An `int` route parameter that isn't one: a TypeError (a 500) once the signature passed.
fn type_error(request: &Request, ignore: &[&str]) -> Response {
    if valid_relative(request, ignore) {
        exceptions::server_error(request)
    } else {
        exceptions::invalid_signature(request)
    }
}

/// `ValidateSignature::relative($ignore)`.
fn valid_relative(request: &Request, ignore: &[&str]) -> bool {
    let ignore: Vec<String> = ignore.iter().map(|name| (*name).to_owned()).collect();
    request.validate_relative_signature(&ignore).is_ok()
}

fn error(status: u16, message: &str) -> Response {
    php_json(status, &json!({ "error": message }))
}

fn set_header(response: &mut Response, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response
            .headers_mut()
            .insert(header::HeaderName::from_static(name), value);
    }
}

/// `getContentTypeForContainer()`.
fn container_type(container: &str) -> &'static str {
    match container.to_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ts" | "m2ts" => "video/mp2t",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        _ => "application/octet-stream",
    }
}

/// Integration lookups the handlers share: the integration, or the error to send.
async fn integration(id: i64, kind: Option<(&str, &str)>) -> laravel::Result<Result<Integration, Response>> {
    let Some(integration) = Integration::query().find(id).await? else {
        return Ok(Err(error(404, "Integration not found")));
    };
    if !integration.enabled {
        return Ok(Err(error(403, "Integration is disabled")));
    }
    if let Some((kind, message)) = kind
        && integration.kind != kind
    {
        return Ok(Err(error(400, message)));
    }
    Ok(Ok(integration))
}

/// Relays an upstream body as it arrives.
fn relay(upstream: client::StreamedResponse) -> Streamed {
    Streamed::channel(move |sender| async move {
        let mut chunks = upstream.chunks();
        while let Some(chunk) = chunks.next().await {
            let Ok(chunk) = chunk else { break };
            sender.send(chunk).await?;
        }
        Ok(())
    })
}

/// `proxyStream()`: an Emby/Jellyfin/Plex item through its direct URL, Range included.
async fn media_stream(request: Request, integration_id: String, segment: String) -> laravel::Result<Response> {
    // `{itemId}.{container}`
    let Some((item, container)) = segment
        .split_once('.')
        .filter(|(item, container)| !item.is_empty() && !container.is_empty())
    else {
        return Ok(exceptions::route_not_found(&request));
    };
    let Some(integration_id) = int_param(&integration_id) else {
        return Ok(type_error(&request, &[]));
    };
    if let Some(response) = rejected(&request, &[]) {
        return Ok(response);
    }
    let integration = match integration(integration_id, None).await? {
        Ok(integration) => integration,
        Err(response) => return Ok(response),
    };
    let input = super::xtream::input(&request);
    let url = integration.direct_stream_url(&input, item, container).await;
    if url.is_empty() {
        return Ok(error(502, "Media server could not resolve stream URL"));
    }
    let range = request.header("range").map(str::to_owned);
    let with_range = |pending: client::PendingRequest| match &range {
        Some(range) => pending.header("Range", range),
        None => pending,
    };
    let Ok(head) = with_range(
        integration
            .guarded(client::head(&url))
            .await
            .header("Accept", "*/*")
            .timeout(10.seconds()),
    )
    .await
    else {
        return Ok(error(500, "Internal server error while proxying stream"));
    };
    let Ok(upstream) = with_range(integration.guarded(client::get(&url)).await.header("Accept", "*/*"))
        .stream()
        .await
    else {
        return Ok(error(500, "Internal server error while proxying stream"));
    };
    let status = if range.is_some() && head.status().as_u16() == 206 {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = Response::new(relay(upstream)).with_status(status);
    set_header(&mut response, "content-type", container_type(container));
    set_header(&mut response, "accept-ranges", "bytes");
    set_header(&mut response, "x-proxied-from", "MediaServer");
    if let Some(length) = head.header("content-length") {
        set_header(&mut response, "content-length", length);
    }
    if let Some(range) = head.header("content-range") {
        set_header(&mut response, "content-range", range);
    }
    Ok(response)
}

/// A local file's bytes from `start`, `length` of them.
fn file_body(path: String, start: u64, length: u64) -> Streamed {
    Streamed::channel(move |sender| async move {
        let mut file = tokio::fs::File::open(&path).await?;
        file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut remaining = length;
        let mut buffer = vec![0u8; 1024 * 1024];
        while remaining > 0 {
            let wanted = buffer.len().min(remaining as usize);
            let read = file.read(&mut buffer[..wanted]).await?;
            if read == 0 {
                break;
            }
            sender.send(buffer[..read].to_vec()).await?;
            remaining -= read as u64;
        }
        Ok(())
    })
}

/// `StreamLocalFile::parseRangeOrThrow()`: `Some(Err)` for a valid but unsatisfiable range,
/// `None` when the header isn't a single range.
fn local_range(range: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^bytes=(\d+)?-(\d+)?$").unwrap());
    let m = RANGE.captures(range)?;
    let start = m.get(1).map(|start| start.as_str().parse::<u64>().unwrap_or(u64::MAX));
    let end = m.get(2).map(|end| end.as_str().parse::<u64>().unwrap_or(u64::MAX));
    if size == 0 {
        return Some(Err(()));
    }
    Some(match (start, end) {
        (None, None) => Err(()),
        (None, Some(0)) => Err(()),
        (None, Some(suffix)) => Ok((size.saturating_sub(suffix), size - 1)),
        (Some(start), end) => {
            let end = end.unwrap_or(size - 1);
            if start >= size || end < start {
                Err(())
            } else {
                Ok((start, end.min(size - 1)))
            }
        }
    })
}

/// `streamLocalMedia()`: a file under one of the integration's paths.
async fn local_media(request: Request, integration_id: String, item: String) -> laravel::Result<Response> {
    let Some(integration_id) = int_param(&integration_id) else {
        return Ok(type_error(&request, &[]));
    };
    if let Some(response) = rejected(&request, &[]) {
        return Ok(response);
    }
    let integration =
        match integration(integration_id, Some(("local", "Integration is not a local media type"))).await? {
            Ok(integration) => integration,
            Err(response) => return Ok(response),
        };
    // The owner picks the folders below, so only an admin's may name this server's
    // (GHSA-p56r-j98w-p8p6)
    if !crate::models::User::reads_local_paths(integration.user_id).await? {
        return Ok(error(403, "Access denied"));
    }
    let Some(path) = php_base64_decode(&item).filter(|path| php::truthy(&Value::String(path.clone()))) else {
        return Ok(error(404, "File not found"));
    };
    let file = std::path::Path::new(&path);
    if !file.exists() {
        return Ok(error(404, "File not found"));
    }
    let configured = laravel::db::table("media_server_integrations")
        .filter(laravel::db::col("id").eq(integration.id))
        .value::<Value>("local_media_paths")
        .await?;
    let real = std::fs::canonicalize(file).ok();
    let link_dir = file.parent().and_then(|dir| std::fs::canonicalize(dir).ok());
    let allowed = crate::playlist::output::items(configured.as_ref()).iter().any(|entry| {
        let Some(allowed) = entry
            .get("path")
            .map(php::to_string)
            .and_then(|path| std::fs::canonicalize(path).ok())
        else {
            return false;
        };
        let within = |candidate: &std::path::Path| candidate == allowed || candidate.starts_with(&allowed);
        real.as_deref().is_some_and(within) || (file.is_file() && link_dir.as_deref().is_some_and(within))
    });
    if !allowed {
        tracing::warn!(
            integration_id,
            "Local media access denied - file outside configured paths"
        );
        return Ok(error(403, "Access denied"));
    }
    let size = std::fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
    let extension = crate::support::php_url::extension(&path).to_lowercase();
    let filename = crate::support::php_url::basename(&path).to_owned();
    Ok(serve_local_file(
        &path,
        size,
        container_type(&extension),
        &filename,
        request.header("range"),
        &[("x-content-duration", "unknown")],
    ))
}

/// `StreamLocalFile::serve()`: the whole file, or the single range asked for (416 when it
/// can't be satisfied).
pub(crate) fn serve_local_file(
    path: &str,
    size: u64,
    mime: &str,
    filename: &str,
    range: Option<&str>,
    extra: &[(&'static str, &str)],
) -> Response {
    let disposition = format!("inline; filename=\"{filename}\"");
    let range = range.filter(|range| !range.is_empty());
    let (status, start, length, content_range) = match range.and_then(|range| local_range(range, size)) {
        Some(Err(())) => {
            let mut response = Response::new("").with_status(StatusCode::RANGE_NOT_SATISFIABLE);
            set_header(&mut response, "content-type", mime);
            set_header(&mut response, "content-range", &format!("bytes */{size}"));
            set_header(&mut response, "accept-ranges", "bytes");
            set_header(&mut response, "content-disposition", &disposition);
            return response;
        }
        Some(Ok((start, end))) => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{size}")),
        ),
        None => (StatusCode::OK, 0, size, None),
    };
    let mut response = Response::new(file_body(path.to_owned(), start, length)).with_status(status);
    set_header(&mut response, "content-type", mime);
    set_header(&mut response, "accept-ranges", "bytes");
    set_header(&mut response, "content-disposition", &disposition);
    for (name, value) in extra {
        set_header(&mut response, name, value);
    }
    set_header(&mut response, "content-length", &length.to_string());
    if let Some(content_range) = content_range {
        set_header(&mut response, "content-range", &content_range);
    }
    response
}

/// `streamWebDavMedia()`: the file from the WebDAV server, with its size from a HEAD.
async fn webdav_media(request: Request, integration_id: String, item: String) -> laravel::Result<Response> {
    let Some(integration_id) = int_param(&integration_id) else {
        return Ok(type_error(&request, &[]));
    };
    if let Some(response) = rejected(&request, &[]) {
        return Ok(response);
    }
    let integration = match integration(integration_id, Some(("webdav", "Integration is not a WebDAV type"))).await? {
        Ok(integration) => integration,
        Err(response) => return Ok(response),
    };
    let Some(path) = php_base64_decode(&item).filter(|path| php::truthy(&Value::String(path.clone()))) else {
        return Ok(error(400, "Invalid item ID"));
    };
    let protocol = if integration.ssl { "https" } else { "http" };
    let mut base = format!("{protocol}://{}", integration.host.clone().unwrap_or_default());
    if let Some(port) = integration
        .port
        .filter(|port| *port != 0 && *port != 80 && *port != 443)
    {
        base.push_str(&format!(":{port}"));
    }
    let encoded = path
        .split('/')
        .map(crate::support::url::rawurlencode)
        .collect::<Vec<_>>()
        .join("/");
    let url = format!("{}/{}", base.trim_end_matches('/'), encoded.trim_start_matches('/'));
    let auth = match (
        integration.webdav_username.clone().filter(|user| !user.is_empty()),
        integration.webdav_password.clone().filter(|pass| !pass.is_empty()),
    ) {
        (Some(user), Some(pass)) => Some(format!(
            "Basic {}",
            crate::support::hash::base64_encode(format!("{user}:{pass}").as_bytes())
        )),
        _ => None,
    };
    let authed = |pending: client::PendingRequest| match &auth {
        Some(auth) => pending.header("Authorization", auth),
        None => pending,
    };
    let head = authed(integration.guarded(client::head(&url)).await.timeout(30.seconds())).await;
    let (status, size) = match &head {
        Ok(head) => (
            head.status().as_u16(),
            head.header("content-length")
                .map_or(0, |length| numbers::int(length).max(0) as u64),
        ),
        Err(_) => (0, 0),
    };
    if !(200..300).contains(&status) {
        tracing::warn!(integration_id, status, "WebDAV media: File not accessible");
        return Ok(error(if status == 0 { 502 } else { status }, "File not accessible"));
    }
    let extension = crate::support::php_url::extension(&path).to_lowercase();
    let filename = crate::support::php_url::basename(&path).to_owned();
    let mut start = 0u64;
    let mut end = size.saturating_sub(1);
    let mut partial = None;
    if let Some(range) = request.header("range")
        && size > 0
    {
        static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"bytes=(\d*)-(\d*)").unwrap());
        if let Some(m) = RANGE.captures(range) {
            start = if m[1].is_empty() {
                0
            } else {
                m[1].parse().unwrap_or(u64::MAX)
            };
            end = if m[2].is_empty() {
                size - 1
            } else {
                m[2].parse().unwrap_or(u64::MAX)
            };
            if start > end || start >= size {
                let mut response = Response::new("").with_status(StatusCode::RANGE_NOT_SATISFIABLE);
                set_header(&mut response, "content-range", &format!("bytes */{size}"));
                return Ok(response);
            }
            end = end.min(size - 1);
            partial = Some(format!("bytes {start}-{end}/{size}"));
        }
    }
    let length = end.wrapping_sub(start).wrapping_add(1);
    let Ok(upstream) = authed(
        integration
            .guarded(client::get(&url))
            .await
            .header("Range", format!("bytes={start}-{end}")),
    )
    .stream()
    .await
    else {
        return Ok(error(500, "Internal server error while streaming WebDAV media"));
    };
    let status = if partial.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = Response::new(relay(upstream)).with_status(status);
    set_header(&mut response, "content-type", container_type(&extension));
    set_header(&mut response, "accept-ranges", "bytes");
    set_header(
        &mut response,
        "content-disposition",
        &format!("inline; filename=\"{filename}\""),
    );
    set_header(&mut response, "content-length", &(length as i64).to_string());
    if let Some(partial) = partial {
        set_header(&mut response, "content-range", &partial);
    }
    Ok(response)
}

/// The AIOStreams routes: a synced channel's or episode's resolved URL, or one cached under
/// a live token.
async fn aiostreams_media(
    request: Request,
    integration_id: String,
    kind: String,
    item: String,
) -> laravel::Result<Response> {
    if !matches!(kind.as_str(), "channel" | "episode" | "live") {
        return Ok(exceptions::route_not_found(&request));
    }
    let item_id = if kind == "live" { Some(0) } else { int_param(&item) };
    let (Some(integration_id), Some(item_id)) = (int_param(&integration_id), item_id) else {
        return Ok(type_error(&request, &["proxy", "client_id"]));
    };
    if let Some(response) = rejected(&request, &["proxy", "client_id"]) {
        return Ok(response);
    }
    let aio = match integration(
        integration_id,
        Some(("aiostreams", "Integration is not an AIOStreams type")),
    )
    .await?
    {
        Ok(aio) => aio,
        Err(response) => return Ok(response),
    };
    let resolved = match kind.as_str() {
        kind @ ("channel" | "episode") => resolved_from(aio_item_data(kind, item_id, integration_id).await?),
        _ => live_token_url(integration_id, &item).await,
    };
    Ok(proxy_resolved(&request, &aio, resolved).await)
}

/// The resolved URL in an item's stored AIOStreams data (decoded when stored as JSON text).
fn resolved_from(data: Option<Value>) -> Option<String> {
    data.and_then(|data| {
        let data = match data {
            Value::String(text) => serde_json::from_str(&text).ok()?,
            other => other,
        };
        data.pointer("/aiostreams/resolved_url")?.as_str().map(str::to_owned)
    })
}

async fn live_token_url(integration_id: i64, token: &str) -> Option<String> {
    php_cache::get(&aiostreams_live_cache_key(integration_id, token))
        .await
        .and_then(|value| value.as_str().map(str::to_owned))
}

/// `streamAioStreamsLiveToken()` for Xtream `aio-{integration}-{token}` playback, whose
/// credentials the stream route checked.
pub(super) async fn aiostreams_live_token(
    request: &Request,
    integration_id: i64,
    token: &str,
) -> laravel::Result<Response> {
    let aio = match integration(
        integration_id,
        Some(("aiostreams", "Integration is not an AIOStreams type")),
    )
    .await?
    {
        Ok(aio) => aio,
        Err(response) => return Ok(response),
    };
    Ok(proxy_resolved(request, &aio, live_token_url(integration_id, token).await).await)
}

/// `mimeForUrl()`.
fn mime_for_url(url: &str) -> &'static str {
    let path = crate::support::php_url::path(url).unwrap_or("");
    match crate::support::php_url::extension(path).to_lowercase().as_str() {
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mpg" | "mpeg" => "video/mpeg",
        "ts" | "m2ts" | "mts" => "video/mp2t",
        "flv" => "video/x-flv",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        _ => "application/octet-stream",
    }
}

/// `resolveStreamContentType()`. Only media types are passed on: a page or an image that runs
/// script would run on the app's address.
fn stream_content_type(upstream: &str, from_url: &str) -> String {
    let normalized = upstream.split(';').next().unwrap_or("").trim().to_lowercase();
    if normalized.starts_with("video/") {
        return upstream.to_owned();
    }
    if from_url != "application/octet-stream" {
        return from_url.to_owned();
    }
    if normalized.starts_with("audio/") || normalized.ends_with("mpegurl") || normalized == "application/dash+xml" {
        upstream.to_owned()
    } else {
        "application/octet-stream".into()
    }
}

/// `proxyResolvedUrl()`: one upstream GET, its status (200 or 206) and headers relayed. An
/// upstream error answers with its status, not as playable media.
async fn proxy_resolved(request: &Request, aio: &Integration, resolved: Option<String>) -> Response {
    let Some(url) = resolved.filter(|url| {
        crate::support::php_url::is_valid(url)
            && matches!(
                crate::support::php_url::parts(url).scheme.as_deref(),
                Some("http" | "https")
            )
    }) else {
        return error(404, "Resolved URL not found. Please re-sync.");
    };
    let url_type = mime_for_url(&url);
    let mut headers = vec![("Accept", "*/*")];
    if let Some(range) = request.header("range") {
        headers.push(("Range", range));
    }
    // Each redirect hop too: an addon or stream host could point at the server's own network
    // (GHSA-mgc8-w788-hqxf), which only an admin's addons may reach
    let reach_private = network_guard::stream_checks_reach_private(Some(aio.user_id)).await;
    let upstream = match network_guard::stream(&url, &headers, reach_private).await {
        network_guard::Stream::Response(upstream) => *upstream,
        network_guard::Stream::Refused(message) => {
            tracing::warn!("AIOStreams media: resolved URL refused: {message}");
            return php_json(403, &json!({ "error": "The resolved upstream URL is not allowed" }));
        }
        network_guard::Stream::Failed => {
            tracing::warn!("AIOStreams media: upstream request failed before any content was received");
            return php_json(502, &json!({ "error": "Failed to reach the resolved upstream URL" }));
        }
    };
    let upstream_status = upstream.status().as_u16();
    if upstream_status >= 400 {
        tracing::warn!("AIOStreams media: the resolved upstream URL answered HTTP {upstream_status}");
        return php_json(
            upstream_status,
            &json!({ "error": format!("The resolved upstream URL answered HTTP {upstream_status}") }),
        );
    }
    let status = match upstream_status {
        206 => StatusCode::PARTIAL_CONTENT,
        _ => StatusCode::OK,
    };
    let upstream_type = upstream.header("content-type").unwrap_or("").to_owned();
    let length = upstream.header("content-length").map(str::to_owned);
    let content_range = upstream.header("content-range").map(str::to_owned);
    let mut response = Response::new(relay(upstream)).with_status(status);
    set_header(
        &mut response,
        "content-type",
        &stream_content_type(&upstream_type, url_type),
    );
    set_header(&mut response, "accept-ranges", "bytes");
    set_header(&mut response, "x-proxied-from", "AIOStreams");
    if let Some(length) = length {
        set_header(&mut response, "content-length", &length);
    }
    if let Some(content_range) = content_range {
        set_header(&mut response, "content-range", &content_range);
    }
    response
}
