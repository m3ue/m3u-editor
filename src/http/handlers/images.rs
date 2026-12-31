//! The artwork routes: the logo proxy (`LogoProxyController`), the media server image proxy
//! (`MediaServerProxyController::proxyImage()`) and the logo repository
//! (`LogoRepositoryController`). Artwork is cached on the editor's local disk by
//! `media::logo_cache`, shared with the editor.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::LazyLock;

use futures_util::TryStreamExt;
use laravel::http::client;
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use laravel::time::ToSpan;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, Writer};
use regex::Regex;
use serde_json::{Value, json};

use crate::http::access::{self, OpenTo};
use crate::http::exceptions;
use crate::http::response::{php_json, redirect};
use crate::media::logo_cache::{self, Cache, ImageProfile, MAX_IMAGE_BYTES};
use crate::media::logos::Logos;
use crate::models::Channel;
use crate::playlist::output::m3u::Environment;
use crate::proxy::media_server::Integration;
use crate::support::settings::GeneralSettings;
use crate::support::url::console_root;
use crate::support::{hash, json as php, network_guard, php_url, version};

/// `MediaServerProxyController::IMAGE_CACHE_HOURS`.
const IMAGE_CACHE_HOURS: i64 = 24;
/// The user agent the logo proxy fetches with.
const LOGO_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";
/// A 1x1 transparent PNG, when the placeholder file is missing.
const TRANSPARENT_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

pub(super) fn routes(router: &mut Router) {
    router.open_to(access::address()).group(|router| {
        router.get(
            "/schedules-direct/{epg}/image/{hash}",
            |Params((epg, image_hash)): Params<(String, String)>, request: Request| {
                schedules_direct_image(request, epg, image_hash)
            },
        );
    });
    router.open_to(access::public()).group(|router| {
        router.get(
            "/logo-proxy/{encoded}",
            |Params(encoded): Params<String>, request: Request| serve_logo(request, encoded),
        );
        router.get(
            "/logo-proxy/{encoded}/{filename}",
            |Params((encoded, _)): Params<(String, String)>, request: Request| serve_logo(request, encoded),
        );
        router.get("/logo-repository", logo_repository);
        router.get("/logo-repository/index.json", logo_repository);
        router.get(
            "/logo-repository/logos/{filename}",
            |Params(filename): Params<String>, request: Request| logo_repository_file(request, filename),
        );
    });
    router.open_to(access::signed(&[])).group(|router| {
        router.get(
            "/media-server/{integration}/image/{item}",
            |Params((integration, item)): Params<(String, String)>, request: Request| {
                media_server_image(request, integration, item, "Primary".to_owned())
            },
        );
        router.get(
            "/media-server/{integration}/image/{item}/{kind}",
            |Params((integration, item, kind)): Params<(String, String, String)>, request: Request| {
                media_server_image(request, integration, item, kind)
            },
        );
    });
}

fn query(request: &Request) -> serde_json::Map<String, Value> {
    crate::http::input::parse_str(request.uri().query().unwrap_or(""))
}

/// `serveLogo()`: the cached copy (sized for the requested profile), else the remote logo
/// fetched and cached, else the placeholder.
async fn serve_logo(request: Request, encoded: String) -> laravel::Result<Response> {
    let settings = GeneralSettings::load().await?;
    let root_url = crate::http::root_url(&request);
    let padded = format!(
        "{}{}",
        encoded.replace('-', "+").replace('_', "/"),
        "=".repeat((4 - encoded.len() % 4) % 4)
    );
    let Some(original) = crate::proxy::upstream::php_base64_decode(&padded).filter(|url| php_url::is_valid(url)) else {
        return Ok(placeholder(&root_url, &settings));
    };
    let profile = resolve_profile(&query(&request), &settings);
    let timezone = settings.timezone();
    let cache = Cache {
        settings: &settings,
        timezone: &timezone,
    };
    if let Some(file) = cache.find_image(&original, profile, None) {
        return Ok(logo_cache::stream_response(
            &file,
            None,
            logo_cache::DEFAULT_MAX_AGE,
            &[],
        ));
    }
    let Some((bytes, content_type)) = fetch_remote_logo(&original).await else {
        return Ok(placeholder(&root_url, &settings));
    };
    let file = cache.store_image(&original, &bytes, Some(&content_type), profile, None);
    Ok(logo_cache::stream_response(
        &file,
        Some(&content_type),
        logo_cache::DEFAULT_MAX_AGE,
        &[],
    ))
}

/// `resolveProfile()`: `?p=` by name, or a `?w=` / `?h=` hint snapped to a profile.
fn resolve_profile(query: &serde_json::Map<String, Value>, settings: &GeneralSettings) -> Option<ImageProfile> {
    if let Some(Value::String(named)) = query.get("p")
        && !named.is_empty()
    {
        return ImageProfile::from_name(named);
    }
    let positive = |key: &str| {
        query
            .get(key)
            .filter(|value| php::is_numeric(value))
            .map(php::int)
            .filter(|value| *value > 0)
    };
    if let Some(width) = positive("w") {
        return Some(ImageProfile::nearest_to_width(width, settings));
    }
    positive("h").map(|_| ImageProfile::Poster)
}

/// `returnPlaceholder()`: the configured logo placeholder's file under `public/`, else a
/// transparent pixel.
fn placeholder(root_url: &str, settings: &GeneralSettings) -> Response {
    let environment = Environment::new(root_url.to_owned(), settings.clone());
    let url = environment.placeholder("logo");
    let path = php_url::path(&url)
        .filter(|path| !path.is_empty())
        .map(|path| version::base_path().join("public").join(path.trim_start_matches('/')))
        .unwrap_or_else(|| version::base_path().join("public").join("placeholder.png"));
    let bytes = std::fs::read(path).unwrap_or_else(|_| hash::base64_decode(TRANSPARENT_PNG));
    let mut response = Response::new(bytes);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    response
}

/// `fetchRemoteLogo()`: a public image of at most `MAX_IMAGE_BYTES` and the pixel limit, its
/// type sniffed when the server doesn't say, SVG sanitized.
async fn fetch_remote_logo(url: &str) -> Option<(Vec<u8>, String)> {
    let network_guard::Fetched { content_type, bytes } =
        network_guard::get(url, Some(LOGO_USER_AGENT), MAX_IMAGE_BYTES).await?;
    if let Some((width, height)) = logo_cache::dimensions(&bytes)
        && !logo_cache::within_pixel_limit(width, height)
    {
        return None;
    }
    let content_type = match content_type.filter(|kind| kind.starts_with("image/")) {
        Some(kind) => kind,
        None => sniff(&bytes)?.to_owned(),
    };
    // By media type (`image/svg+xml; charset=utf-8` too) or by body, which the cached copy is
    // served by: no SVG reaches the cache unsanitized (GHSA-3f8j-m3wq-r28h)
    let media_type = content_type.split(';').next().unwrap_or("").trim().to_lowercase();
    if media_type == "image/svg+xml" || logo_cache::is_svg(&bytes) {
        let sanitized = sanitize_svg(&bytes)?;
        return Some((sanitized, "image/svg+xml".to_owned()));
    }
    Some((bytes, content_type))
}

/// `sniffImageMimeType()`.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() {
        return None;
    }
    logo_cache::sniff_raster_mime(bytes).or_else(|| logo_cache::is_svg(bytes).then_some("image/svg+xml"))
}

/// `sanitizeSvg()`: scripting elements removed, event handlers and `javascript:` / `data:text`
/// links stripped. `None` when the SVG doesn't parse.
fn sanitize_svg(bytes: &[u8]) -> Option<Vec<u8>> {
    const UNSAFE: [&str; 5] = ["script", "foreignobject", "iframe", "object", "embed"];
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    let mut skip_depth = 0usize;
    let mut buffer = Vec::new();
    let mut has_root = false;
    let mut declared = false;
    // A start tag held back until its first child, so an empty element prints as `<x/>`
    let mut pending: Option<BytesStart<'static>> = None;
    loop {
        let event = reader.read_event_into(&mut buffer).ok()?;
        if !matches!(event, Event::End(_))
            && let Some(start) = pending.take()
        {
            writer.write_event(Event::Start(start)).ok()?;
        }
        match event {
            Event::Eof => break,
            Event::Start(start) => {
                if skip_depth > 0 || is_unsafe(&start, &UNSAFE) {
                    skip_depth += 1;
                } else {
                    has_root = true;
                    pending = Some(clean_attributes(&start)?);
                }
            }
            Event::Empty(start) => {
                if skip_depth == 0 && !is_unsafe(&start, &UNSAFE) {
                    has_root = true;
                    writer.write_event(Event::Empty(clean_attributes(&start)?)).ok()?;
                }
            }
            Event::End(end) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                } else if let Some(start) = pending.take() {
                    writer.write_event(Event::Empty(start)).ok()?;
                } else {
                    writer.write_event(Event::End(end)).ok()?;
                }
            }
            Event::Decl(decl) => {
                declared = true;
                writer.write_event(Event::Decl(decl)).ok()?;
                writer.get_mut().get_mut().push(b'\n');
            }
            other if skip_depth == 0 => {
                writer.write_event(other).ok()?;
            }
            _ => {}
        }
        buffer.clear();
    }
    if !has_root {
        return None;
    }
    let mut out = writer.into_inner().into_inner();
    if !declared {
        let mut with_decl = b"<?xml version=\"1.0\"?>\n".to_vec();
        with_decl.append(&mut out);
        out = with_decl;
    }
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    Some(out)
}

fn is_unsafe(start: &BytesStart<'_>, unsafe_tags: &[&str]) -> bool {
    let name = start.local_name().as_ref().to_lowercase();
    unsafe_tags.contains(&name.as_str())
}

/// A start tag without its event handlers and scriptable links.
fn clean_attributes(start: &BytesStart<'_>) -> Option<BytesStart<'static>> {
    static HANDLER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^on\w+$").unwrap());
    let name = start.name().as_ref().to_owned();
    let mut clean = BytesStart::new(name);
    for attribute in start.attributes() {
        let attribute = attribute.ok()?;
        let key = attribute.key.as_ref().to_owned();
        let local = attribute.key.local_name().as_ref().to_lowercase();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()?
            .into_owned();
        let link = matches!(local.as_str(), "href" | "src" | "action" | "formaction");
        if HANDLER.is_match(&local) || (link && scriptable(&value)) {
            continue;
        }
        clean.push_attribute((key.as_str(), value.as_str()));
    }
    Some(clean)
}

/// A link value that runs script once control characters and whitespace are gone.
fn scriptable(value: &str) -> bool {
    let normalized: String = value
        .chars()
        .filter(|character| !character.is_whitespace() && (*character as u32) > 0x1f)
        .collect::<String>()
        .to_lowercase();
    normalized.starts_with("javascript:") || normalized.starts_with("data:text")
}

/// `proxyImage()`: a media server's artwork, cached at the size its image type calls for.
async fn media_server_image(
    request: Request,
    integration_id: String,
    item_id: String,
    image_type: String,
) -> laravel::Result<Response> {
    let requested = query(&request).get("v").map_or(0, php::int);
    let current = crate::config::editor().media_server_url_version();
    if requested != current {
        tracing::warn!(requested, current, "Media server proxy URL rejected - stale version");
        return Ok(php_json(
            403,
            &json!({ "error": "This URL is no longer valid. Please re-sync to generate a new one." }),
        ));
    }
    let Some(integration_id) = crate::support::numbers::numeric(&integration_id)
        .filter(|number| number.fract() == 0.0)
        .map(|number| number as i64)
    else {
        // `int $integrationId`: a TypeError
        return Ok(exceptions::server_error(&request));
    };
    match media_server_image_inner(integration_id, &item_id, &image_type).await {
        Ok(response) => Ok(response),
        Err(error) => {
            tracing::error!(integration_id, item_id, image_type, error = %error, "Exception in media server image proxy");
            Ok(php_json(
                500,
                &json!({ "error": "Internal server error while proxying image" }),
            ))
        }
    }
}

fn media_image_response(file: &str, content_type: Option<&str>) -> Response {
    logo_cache::stream_response(
        file,
        content_type,
        IMAGE_CACHE_HOURS * 3600,
        &[("X-Proxied-From", "MediaServer".to_owned())],
    )
}

async fn media_server_image_inner(integration_id: i64, item_id: &str, image_type: &str) -> laravel::Result<Response> {
    let Some(integration) = Integration::query().find(integration_id).await? else {
        return Ok(php_json(404, &json!({ "error": "Integration not found" })));
    };
    if !integration.enabled {
        return Ok(php_json(403, &json!({ "error": "Integration is disabled" })));
    }
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let cache = Cache {
        settings: &settings,
        timezone: &timezone,
    };
    let profile = ImageProfile::from_media_server_image_type(image_type);
    let key = logo_cache::media_server_source_key(integration_id, item_id, image_type);
    if let Some(file) = cache.find_image(&key, Some(profile), Some(IMAGE_CACHE_HOURS)) {
        return Ok(media_image_response(&file, None));
    }

    let max_width = profile.max_width(&settings);
    let fetched = match fetch_media_image(&integration, item_id, image_type, max_width).await {
        // A server that rejects the resize request still serves the original
        Ok(response) if max_width.is_some() && !response.successful() && response.status().as_u16() != 404 => {
            fetch_media_image(&integration, item_id, image_type, None).await
        }
        other => other,
    };
    let response = match fetched {
        Ok(response) => response,
        Err(error) => {
            // The server is unreachable: an expired copy beats a broken image
            if let Some(file) = find_any_copy(&key) {
                return Ok(media_image_response(&file, None));
            }
            return Err(error);
        }
    };
    if response.successful() {
        let content_type = response
            .header("Content-Type")
            .filter(|kind| !kind.is_empty())
            .unwrap_or("image/jpeg")
            .to_owned();
        let file = cache.store_image(&key, response.bytes(), Some(&content_type), Some(profile), None);
        return Ok(media_image_response(&file, Some(&content_type)));
    }
    if let Some(file) = find_any_copy(&key) {
        return Ok(media_image_response(&file, None));
    }
    let status = response.status().as_u16();
    tracing::warn!(
        integration_id,
        item_id,
        image_type,
        status,
        "Failed to fetch media server image"
    );
    Ok(php_json(
        status,
        &json!({ "error": "Failed to fetch image from media server", "status": status }),
    ))
}

/// `getDirectImageUrl()` fetched with `Accept: image/*`.
async fn fetch_media_image(
    integration: &Integration,
    item_id: &str,
    image_type: &str,
    max_width: Option<i64>,
) -> laravel::Result<client::Response> {
    let url = direct_image_url(integration, item_id, image_type, max_width);
    integration
        .guarded(client::get(url))
        .await
        .header("Accept", "image/*")
        .timeout(30.seconds())
        .await
        .map_err(|error| laravel::Error::msg(error.to_string()))
}

/// `getDirectImageUrl()`: Emby/Jellyfin's image endpoint, or Plex's (through its photo
/// transcoder when resized). Other servers have none.
fn direct_image_url(integration: &Integration, item_id: &str, image_type: &str, max_width: Option<i64>) -> String {
    let base = integration.base_url();
    let key = integration.api_key.clone().unwrap_or_default();
    match integration.kind.as_str() {
        "emby" | "jellyfin" => {
            let parameter = if integration.kind == "jellyfin" {
                "ApiKey"
            } else {
                "api_key"
            };
            let url = format!("{base}/Items/{item_id}/Images/{image_type}?{parameter}={key}");
            match max_width.filter(|width| *width != 0) {
                Some(width) => format!("{url}&maxWidth={width}"),
                None => url,
            }
        }
        "plex" => {
            let thumb = if image_type == "Primary" { "thumb" } else { "art" };
            let path = format!("/library/metadata/{item_id}/{thumb}");
            match max_width.filter(|width| *width != 0) {
                None => format!("{base}{path}?X-Plex-Token={key}"),
                Some(width) => format!(
                    "{base}/photo/:/transcode?{}",
                    crate::proxy::media_server::http_build_query(&[
                        ("width".into(), width.to_string()),
                        ("height".into(), (width * 4).to_string()),
                        ("upscale".into(), "0".into()),
                        ("url".into(), path),
                        ("X-Plex-Token".into(), key),
                    ])
                ),
            }
        }
        _ => String::new(),
    }
}

/// `findAnyCopy()`: the original, else the widest size copy, whatever its age.
fn find_any_copy(key: &str) -> Option<String> {
    if let Some(original) = logo_cache::find_cache_file(key) {
        return Some(original);
    }
    static VARIANT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@w(\d+)\.").unwrap());
    let prefix = format!("{}@w", logo_cache::cache_key_for_url(key));
    let directory = crate::support::storage::local_disk().join(logo_cache::CACHE_DIRECTORY);
    let mut best: Option<(i64, String)> = None;
    for entry in std::fs::read_dir(directory).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&prefix) {
            continue;
        }
        if let Some(width) = VARIANT
            .captures(&name)
            .map(|captures| crate::support::numbers::int(&captures[1]))
            && best.as_ref().is_none_or(|(widest, _)| width > *widest)
        {
            best = Some((width, format!("{}/{name}", logo_cache::CACHE_DIRECTORY)));
        }
    }
    best.map(|(_, file)| file)
}

/// `LogoRepositoryController::isEnabled()`.
async fn repository_enabled() -> laravel::Result<GeneralSettings> {
    GeneralSettings::load().await
}

/// `index()`: every enabled live channel's logo under a stable file name.
async fn logo_repository(request: Request) -> laravel::Result<Response> {
    let settings = repository_enabled().await?;
    if !settings.bool("logo_repository_enabled", true) {
        return Ok(exceptions::abort(&request, 404, ""));
    }
    let root_url = crate::http::root_url(&request);
    let mut logos = build_index(&settings).await?;
    for entry in &mut logos {
        for key in ["logo", "repository_url"] {
            entry[key] = json!(for_visitor(&php::to_string(&entry[key]), &root_url));
        }
    }
    let name = crate::config::editor().app_name.unwrap_or_else(|| "m3u editor".into());
    Ok(php_json(
        200,
        &json!({
            "name": format!("{name} Logo Repository"),
            "base_url": format!("{root_url}/logo-repository"),
            "count": logos.len(),
            "logos": logos,
        }),
    ))
}

/// `show()`: the logo behind a repository file name, by redirect.
async fn logo_repository_file(request: Request, filename: String) -> laravel::Result<Response> {
    let settings = repository_enabled().await?;
    if !settings.bool("logo_repository_enabled", true) {
        return Ok(exceptions::abort(&request, 404, ""));
    }
    let root_url = crate::http::root_url(&request);
    let index = build_index(&settings).await?;
    let wanted = normalize_slug(php_url::filename(&filename));
    let entry = index
        .iter()
        .find(|entry| normalize_slug(php_url::filename(&php::to_string(&entry["filename"]))) == wanted)
        .or_else(|| {
            index.iter().find(|entry| {
                entry["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.iter().any(|alias| alias.as_str() == Some(wanted.as_str())))
            })
        });
    match entry {
        Some(entry) => Ok(redirect(&for_visitor(&php::to_string(&entry["logo"]), &root_url), None)),
        None => Ok(exceptions::abort(&request, 404, "")),
    }
}

/// An address of the app's in the index, under the one this visitor came by.
fn for_visitor(url: &str, root_url: &str) -> String {
    match url.strip_prefix(&console_root()).filter(|path| path.starts_with('/')) {
        Some(path) => format!("{root_url}{path}"),
        None => url.to_owned(),
    }
}

/// `getIndex()`: the index, cached for half an hour (shared with the editor). Its addresses are
/// the app's own, as every visitor gets the one cached.
async fn build_index(settings: &GeneralSettings) -> laravel::Result<Vec<Value>> {
    let environment = crate::config::editor().app_env.unwrap_or_else(|| "production".into());
    let key = format!("logo_repository.index.v2.{environment}");
    if let Some(Value::Array(cached)) = crate::support::php_cache::get(&key).await {
        return Ok(cached);
    }
    let index = fresh_index(&console_root(), settings).await?;
    crate::support::php_cache::put(&key, &Value::Array(index.clone()), 1800).await;
    Ok(index)
}

/// "Refresh Logo Repository" (`clearCache()`, then `getIndex()`): the cached index dropped
/// (with the old version's key) and built again. Returns how many entries it holds.
pub async fn refresh_logo_repository() -> laravel::Result<usize> {
    let environment = crate::config::editor().app_env.unwrap_or_else(|| "production".into());
    crate::support::php_cache::forget_many(&[
        "logo_repository.index.v1".to_owned(),
        format!("logo_repository.index.v2.{environment}"),
    ])
    .await;
    let settings = GeneralSettings::load().await?;
    Ok(build_index(&settings).await?.len())
}

/// `buildIndex()`.
async fn fresh_index(root_url: &str, settings: &GeneralSettings) -> laravel::Result<Vec<Value>> {
    let environment = Environment::new(root_url.to_owned(), settings.clone());
    let logos = Logos {
        environment: &environment,
    };
    let placeholder = environment.placeholder("logo");
    let mut pages = Channel::query()
        .filter(Channel::enabled.eq(true) & Channel::is_vod.eq(false) & Channel::is_aio_failover_clone.eq(false))
        .chunk_by_id(1000);
    let mut used = HashSet::new();
    let mut entries = Vec::new();
    while let Some(channels) = pages.try_next().await? {
        let urls = logos.channel_logo_urls(&channels).await?;
        for (channel, logo) in channels.iter().zip(urls) {
            entries.extend(index_entry(root_url, &placeholder, channel, logo, &mut used));
        }
    }
    Ok(entries)
}

/// A channel's entry, under a file name none before it has `used`, or `None` when it has no logo
/// or no name to file it under.
fn index_entry(
    root_url: &str,
    placeholder: &str,
    channel: &Channel,
    mut logo: String,
    used: &mut HashSet<String>,
) -> Option<Value> {
    if logo.is_empty() || logo == placeholder {
        return None;
    }
    if !php_url::is_valid(&logo) {
        if !logo.starts_with('/') {
            return None;
        }
        logo = format!("{root_url}{logo}");
    }
    let mut slugs: Vec<String> = Vec::new();
    for candidate in [&channel.name_custom, &channel.name, &channel.title, &channel.stream_id]
        .into_iter()
        .flatten()
    {
        let slug = normalize_slug(candidate);
        if !slug.is_empty() && !slugs.contains(&slug) {
            slugs.push(slug);
        }
    }
    let primary = slugs.first()?;
    let mut filename = format!("{primary}.png");
    let mut counter = 2;
    while !used.insert(filename.clone()) {
        filename = format!("{primary}-{counter}.png");
        counter += 1;
    }
    Some(json!({
        "filename": filename,
        "logo": logo,
        "name": channel.name_custom.as_ref().or(channel.name.as_ref()),
        "channel_id": channel.id,
        "aliases": slugs,
        "repository_url": format!("{root_url}/logo-repository/logos/{}", crate::support::url::rawurlencode(&filename)),
    }))
}

/// `normalizeSlug()`.
fn normalize_slug(value: &str) -> String {
    static NON_ALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[^a-z0-9]+").unwrap());
    let value = value
        .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .to_lowercase()
        .replace('&', " and ");
    NON_ALNUM.replace_all(&value, "-").trim_matches('-').to_owned()
}

/// `SchedulesDirectImageProxyController::proxyImage()`.
async fn schedules_direct_image(request: Request, epg: String, image_hash: String) -> laravel::Result<Response> {
    use crate::epg::schedules_direct::image::{self, Answer};
    // It's put in the address asked for with the owner's token
    if image_hash == ".." || image_hash.contains(['/', '\\', '?', '#']) {
        return Ok(exceptions::route_not_found(&request));
    }
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let input = crate::http::input::Input::new(request.uri().query().unwrap_or(""), None, &[], true);
    let version = input.get("v").filter(|value| value.is_string()).map(php::to_string);
    Ok(
        match image::proxy(&settings, &timezone, &epg, &image_hash, version.as_deref()).await? {
            Answer::Image(file, content_type) => logo_cache::stream_response(
                &file,
                content_type.as_deref(),
                86_400,
                &[("X-Proxied-From", "SchedulesDirect".to_owned())],
            ),
            Answer::Json(status, body) => php_json(status, &body),
        },
    )
}
