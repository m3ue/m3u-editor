//! A network's HLS broadcast (`NetworkHlsController`): its playlist fetched from the m3u-proxy
//! and rewritten to come back through here, its segments redirected to the proxy, and, with
//! subtitles on, a synthesized master playlist and its variant sub-playlists. An on-demand
//! broadcast starts on its first request.

use laravel::http::client;
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use std::sync::LazyLock;

use crate::http::exceptions;
use crate::http::response::{php_text, redirect};
use crate::models::BroadcastNetwork;
use crate::network::broadcast::Broadcaster;
use crate::support::php_cache::CacheLock;
use crate::support::settings::GeneralSettings;

static SEGMENT: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^live[0-9]+$").expect("valid"));
static VARIANT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^live[^/]*\.(?:ts|vtt|m3u8)$").expect("valid"));
static PLAYLIST_SEGMENT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?m)^(live\d+\.ts)$").expect("valid"));
static VARIANT_SEGMENT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?m)^(live[^\s]*\.(?:ts|vtt))$").expect("valid"));

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/network/{network}/live.m3u8",
        |Params(network): Params<String>, request: Request| playlist(network, request),
    );
    router.get(
        "/network/{network}/{file}",
        |Params((network, file)): Params<(String, String)>, request: Request| segment(network, file, request),
    );
    router.get(
        "/network/{network}/hls-variant/{filename}",
        |Params((network, filename)): Params<(String, String)>, request: Request| variant(network, filename, request),
    );
}

/// `Network::resolveRouteBinding()`: a uuid, else the id (`None` is
/// [`super::network::binding_missed`]).
async fn bound(value: &str) -> laravel::Result<Option<BroadcastNetwork>> {
    let is_uuid = value.len() == 36
        && value.char_indices().all(|(index, character)| match index {
            8 | 13 | 18 | 23 => character == '-',
            _ => character.is_ascii_hexdigit(),
        });
    if is_uuid {
        let uuid = laravel::str::Uuid::try_parse(value).map_err(|error| laravel::Error::msg(error.to_string()))?;
        return BroadcastNetwork::query()
            .filter(BroadcastNetwork::uuid.eq(uuid))
            .first()
            .await;
    }
    match (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<i64>().ok())
        .flatten()
    {
        Some(id) => Broadcaster::find(id).await,
        None => Ok(None),
    }
}

fn wants_on_demand(network: &BroadcastNetwork) -> bool {
    network.enabled && network.broadcast_requested && network.broadcast_on_demand
}

/// `playlist()`: the live playlist with its segments pointed back here (or the subtitle
/// master playlist). An on-demand broadcast cold-starts first, one request at a time.
async fn playlist(value: String, request: Request) -> laravel::Result<Response> {
    let Some(mut network) = bound(&value).await? else {
        return Ok(super::network::binding_missed(&request, &value));
    };
    if !network.broadcast_enabled {
        return Ok(php_text(404, "Broadcast not enabled for this network"));
    }
    let service = Broadcaster::load().await?;
    if wants_on_demand(&network) && !network.is_broadcasting() {
        let name = format!("network.on_demand.start.{}", network.id);
        if let Some(lock) = CacheLock::try_acquire(&name, 10).await {
            let started = async {
                if let Some(fresh) = Broadcaster::find(network.id).await? {
                    network = fresh;
                }
                if !network.is_broadcasting() {
                    service.mark_connection_seen(&mut network).await?;
                    service.start_now(&mut network).await?;
                }
                Ok::<_, laravel::Error>(())
            }
            .await;
            lock.release().await;
            started?;
        }
    }

    let Some(response) = fetch_playlist(&network).await else {
        return Ok(php_text(503, "Broadcast not available"));
    };
    if !response.successful() {
        return Ok(php_text(response.status().as_u16(), "Broadcast not available"));
    }
    let uuid = network.uuid_string();
    let root_url = crate::http::root_url(&request);
    let body = if service.subtitles_enabled_for_current_broadcast(&network).await? {
        // FFmpeg writes the WebVTT sub-playlist but never a master playlist naming it
        let variant_base = format!("{root_url}/network/{uuid}/hls-variant");
        [
            "#EXTM3U".to_owned(),
            "#EXT-X-VERSION:3".to_owned(),
            format!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Subtitle\",DEFAULT=NO,AUTOSELECT=YES,URI=\"{variant_base}/live_vtt.m3u8\""
            ),
            "#EXT-X-STREAM-INF:BANDWIDTH=1400000,SUBTITLES=\"subs\"".to_owned(),
            format!("{variant_base}/live.m3u8"),
            String::new(),
        ]
        .join("\n")
    } else {
        let base = format!("{root_url}/network/{uuid}");
        PLAYLIST_SEGMENT
            .replace_all(&response.text(), |captures: &regex::Captures<'_>| {
                format!("{base}/{}", &captures[1])
            })
            .into_owned()
    };
    Ok(hls(body))
}

/// `segment()`: the proxy's segment, an on-demand broadcast's viewer noted (and started).
async fn segment(value: String, file: String, request: Request) -> laravel::Result<Response> {
    // The routes registered before `{segment}.ts`: the stream, what's on and the M3U
    let container = file
        .strip_prefix("stream.")
        .filter(|container| matches!(*container, "ts" | "mp4" | "mkv" | "avi" | "webm" | "mov"));
    if container.is_some() || file == "now-playing" || file == "playlist.m3u" {
        let Some(network) = bound(&value).await? else {
            return Ok(super::network::binding_missed(&request, &value));
        };
        return match container {
            Some(container) => super::network_playlist::stream(&request, &network, container).await,
            None if file == "now-playing" => super::network_playlist::now_playing(&request, &network).await,
            None => super::network_playlist::single(&request, &network).await,
        };
    }
    // Another file falls through to the Xtream stream route (`/{username}/{password}/{stream}`)
    let Some(segment) = file.strip_suffix(".ts").filter(|segment| SEGMENT.is_match(segment)) else {
        return super::stream::direct_route(request).await;
    };
    let Some(mut network) = bound(&value).await? else {
        return Ok(super::network::binding_missed(&request, &value));
    };
    if !network.broadcast_enabled {
        return Ok(php_text(404, "Broadcast not enabled for this network"));
    }
    if wants_on_demand(&network) {
        let service = Broadcaster::load().await?;
        service.mark_connection_seen(&mut network).await?;
        if !network.is_broadcasting() {
            service.start_requested(&mut network).await?;
        }
    }
    let public = public_url(&request).await?;
    Ok(redirect(
        &format!("{public}/broadcast/{}/segment/{segment}.ts", network.uuid_string()),
        None,
    ))
}

/// `variant()`: with subtitles on, a sub-playlist fetched and rewritten to come back here, or
/// a segment redirected to the proxy.
async fn variant(value: String, filename: String, request: Request) -> laravel::Result<Response> {
    if !VARIANT.is_match(&filename) {
        return Ok(exceptions::route_not_found(&request));
    }
    let Some(mut network) = bound(&value).await? else {
        return Ok(super::network::binding_missed(&request, &value));
    };
    if !network.broadcast_enabled {
        return Ok(php_text(404, "Broadcast not enabled for this network"));
    }
    if !filename.ends_with(".m3u8") {
        if wants_on_demand(&network) {
            Broadcaster::load().await?.mark_connection_seen(&mut network).await?;
        }
        let public = public_url(&request).await?;
        return Ok(redirect(
            &format!("{public}/broadcast/{}/segment/{filename}", network.uuid_string()),
            None,
        ));
    }
    let Some(response) = proxy_get(&format!("/broadcast/{}/segment/{filename}", network.uuid_string())).await else {
        return Ok(php_text(503, "Not available"));
    };
    if !response.successful() {
        return Ok(php_text(response.status().as_u16(), "Not available"));
    }
    let variant_base = format!(
        "{}/network/{}/hls-variant",
        crate::http::root_url(&request),
        network.uuid_string()
    );
    let body = VARIANT_SEGMENT
        .replace_all(&response.text(), |captures: &regex::Captures<'_>| {
            format!("{variant_base}/{}", &captures[1])
        })
        .into_owned();
    Ok(hls(body))
}

fn hls(body: String) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/vnd.apple.mpegurl"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, must-revalidate"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    response
}

/// `M3uProxyService::getPublicUrl()` for this request.
async fn public_url(request: &Request) -> laravel::Result<String> {
    let settings = GeneralSettings::load().await?;
    let environment = crate::playlist::output::m3u::Environment::new(crate::http::root_url(request), settings.clone());
    Ok(crate::proxy::streams::proxy_public_url(
        &crate::http::scheme_and_host(request),
        &environment.base_url,
        &settings,
    ))
}

/// A GET on the proxy's API with a 10 second timeout; `None` when it can't be reached.
async fn proxy_get(path: &str) -> Option<client::Response> {
    let base = crate::proxy::client::api_base_url()?;
    let mut fetch = client::get(format!("{base}{path}")).timeout(10.seconds());
    if let Some(token) = crate::proxy::client::api_token() {
        fetch = fetch.header("X-API-Token", token);
    }
    fetch.await.ok()
}

/// `fetchPlaylistResponse()`: the proxy's live playlist. Right after an on-demand start it's
/// polled until FFmpeg has written enough segments for a player to begin.
async fn fetch_playlist(network: &BroadcastNetwork) -> Option<client::Response> {
    let path = format!("/broadcast/{}/live.m3u8", network.uuid_string());
    let mut response = proxy_get(&path).await?;

    let editor = crate::config::editor();
    let wait_seconds = editor.broadcast_on_demand_startup_wait_seconds().max(0);
    let poll_ms = editor.broadcast_on_demand_startup_poll_ms().max(100);
    let min_segments = editor.broadcast_on_demand_startup_min_segments().max(1);
    let timezone = crate::support::app_time::timezone(Some(&GeneralSettings::load().await.ok()?.timezone_name()));

    let started_recently = network.broadcast_started_at.is_some_and(|started| {
        started.to_zoned_datetime(timezone.clone()).is_ok_and(|started| {
            let cutoff = crate::support::app_time::instant().as_second() - (wait_seconds + 2).max(1);
            started.timestamp().as_second() >= cutoff
        })
    });
    let waitable =
        |response: &client::Response| response.successful() || matches!(response.status().as_u16(), 404 | 503);
    let has_runway = response.successful() && has_minimum_segments(&response.text(), min_segments);
    let should_wait = network.broadcast_on_demand
        && network.broadcast_requested
        && network.is_broadcasting()
        && started_recently
        && !has_runway
        && waitable(&response);
    if !should_wait {
        return Some(response);
    }

    // Counted in iterations, not wall-clock time
    let iterations = (wait_seconds * 1000 + poll_ms - 1) / poll_ms;
    for _ in 0..iterations {
        laravel::task::sleep(std::time::Duration::from_millis(poll_ms as u64)).await;
        response = proxy_get(&path).await?;
        if response.successful() && has_minimum_segments(&response.text(), min_segments) {
            return Some(response);
        }
        if !waitable(&response) {
            return Some(response);
        }
    }
    Some(response)
}

/// `hasMinimumPlaylistSegments()`.
fn has_minimum_segments(playlist: &str, min_segments: i64) -> bool {
    if min_segments <= 1 {
        return true;
    }
    let count = playlist.lines().filter(|line| SEGMENT_LINE.is_match(line)).count();
    count as i64 >= min_segments
}

static SEGMENT_LINE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^live\d+\.ts$").expect("valid"));
