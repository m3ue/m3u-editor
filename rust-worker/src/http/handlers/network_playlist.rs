//! Networks as live channels (`NetworkPlaylistController`): a user's or a media server's
//! enabled networks as an M3U and a guide, and one network's M3U; and what a network is
//! playing (`NetworkStreamController`): its current programme's content through the proxy,
//! and a summary of it.

use laravel::db::{Condition, col};
use laravel::http::{HeaderValue, Streamed, header};
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::network::{guide, set_headers};
use super::playlist::NetworkRow;
use crate::http::exceptions;
use crate::jobs::ControlNetworkBroadcast;
use crate::models::{BroadcastNetwork, NetworkProgramme, User};
use crate::network::epg::{Guide, networks};
use crate::proxy::media_server::Integration;
use crate::support::{app_time, json as php_json, numbers};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/networks/{record}/playlist.m3u",
        |Params(user): Params<String>, request: Request| user_playlist(user, request),
    );
    router.get(
        "/networks/{record}/epg.xml",
        |Params(user): Params<String>, request: Request| user_guide(user, request),
    );
    router.get(
        "/media-integration/{integration}/networks/playlist.m3u",
        |Params(integration): Params<String>, request: Request| integration_playlist(integration, request),
    );
    router.get(
        "/media-integration/{integration}/networks/epg.xml",
        |Params(integration): Params<String>, request: Request| integration_guide(integration, request),
    );
}

/// An implicit binding by id: the id, or the response for one that isn't there (a value the
/// id column can't hold is a query error).
async fn bound_id<F, Fut>(
    request: &Request,
    model: &str,
    value: &str,
    exists: F,
) -> laravel::Result<Result<i64, Response>>
where
    F: FnOnce(i64) -> Fut,
    Fut: std::future::Future<Output = laravel::Result<bool>>,
{
    let id = (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<i64>().ok())
        .flatten();
    let Some(id) = id else {
        return Ok(Err(exceptions::server_error(request)));
    };
    if exists(id).await? {
        Ok(Ok(id))
    } else {
        Ok(Err(exceptions::model_not_found(request, model, &[value])))
    }
}

async fn user_id(request: &Request, value: &str) -> laravel::Result<Result<i64, Response>> {
    bound_id(request, "User", value, |id| async move {
        Ok(User::query().filter(User::id.eq(id)).first().await?.is_some())
    })
    .await
}

async fn integration(request: &Request, value: &str) -> laravel::Result<Result<Integration, Response>> {
    let id = match bound_id(request, "MediaServerIntegration", value, |_| async { Ok(true) }).await? {
        Ok(id) => id,
        Err(response) => return Ok(Err(response)),
    };
    match Integration::query().filter(Integration::id.eq(id)).first().await? {
        Some(integration) => Ok(Ok(integration)),
        None => Ok(Err(exceptions::model_not_found(
            request,
            "MediaServerIntegration",
            &[value],
        ))),
    }
}

/// The M3U of the networks, pointing at their guide.
fn m3u(request: &Request, networks: &[NetworkRow], epg_url: &str, filename: &str) -> Response {
    let root = crate::http::root_url(request);
    let mut body = format!("#EXTM3U x-tvg-url=\"{epg_url}\"\n");
    for network in networks {
        body.push_str(&network.entry(&root, &root, true));
    }
    m3u_response(body, filename)
}

fn m3u_response(body: String, filename: &str) -> Response {
    let streamed = Streamed::new(futures_util::stream::once(async move { body }))
        .content_type("audio/x-mpegurl")
        .with_header("Cache-Control", "no-cache, no-store, must-revalidate");
    let mut response = Response::new(streamed);
    if let Ok(value) = HeaderValue::from_bytes(format!("inline; filename=\"{filename}\"").as_bytes()) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// `streamXmltvForNetworks()`: every network's channel, then each one's schedule.
async fn guide_response(
    request: &Request,
    condition: Condition,
    missing: &str,
    filename: &str,
) -> laravel::Result<Response> {
    let found = networks(condition).await?;
    if found.is_empty() {
        return Ok(exceptions::abort(request, 404, missing));
    }
    let guide: Guide = guide(request).await?;
    let streamed = Streamed::channel(move |sender| async move {
        let mut head = guide.header();
        for network in &found {
            head.push_str(&guide.channel(network));
        }
        sender.send(head).await?;
        for network in &found {
            guide
                .programmes(network, |chunk| {
                    let sender = sender.clone();
                    async move { sender.send(chunk).await }
                })
                .await?;
        }
        sender.send(Guide::footer()).await
    });
    let mut response = Response::new(streamed);
    set_headers(&mut response, "application/xml", filename);
    Ok(response)
}

/// `__invoke()`: the user's enabled networks.
async fn user_playlist(value: String, request: Request) -> laravel::Result<Response> {
    let user = match user_id(&request, &value).await? {
        Ok(user) => user,
        Err(response) => return Ok(response),
    };
    let found = NetworkRow::listed(col("user_id").eq(user) & col("enabled").eq(true)).await?;
    if found.is_empty() {
        return Ok(exceptions::abort(&request, 404, "No enabled networks found"));
    }
    let epg_url = format!("{}/networks/{user}/epg.xml", crate::http::root_url(&request));
    Ok(m3u(&request, &found, &epg_url, "networks.m3u"))
}

/// `epg()`.
async fn user_guide(value: String, request: Request) -> laravel::Result<Response> {
    let user = match user_id(&request, &value).await? {
        Ok(user) => user,
        Err(response) => return Ok(response),
    };
    guide_response(
        &request,
        col("user_id").eq(user) & col("enabled").eq(true),
        "No enabled networks found",
        "networks-epg.xml",
    )
    .await
}

/// `forIntegration()`.
async fn integration_playlist(value: String, request: Request) -> laravel::Result<Response> {
    let integration = match integration(&request, &value).await? {
        Ok(integration) => integration,
        Err(response) => return Ok(response),
    };
    let found =
        NetworkRow::listed(col("media_server_integration_id").eq(integration.id) & col("enabled").eq(true)).await?;
    if found.is_empty() {
        return Ok(exceptions::abort(
            &request,
            404,
            "No enabled networks found for this integration",
        ));
    }
    let epg_url = format!(
        "{}/media-integration/{}/networks/epg.xml",
        crate::http::root_url(&request),
        integration.id
    );
    Ok(m3u(
        &request,
        &found,
        &epg_url,
        &format!("{}-networks.m3u", integration.name),
    ))
}

/// `epgForIntegration()`.
async fn integration_guide(value: String, request: Request) -> laravel::Result<Response> {
    let integration = match integration(&request, &value).await? {
        Ok(integration) => integration,
        Err(response) => return Ok(response),
    };
    guide_response(
        &request,
        col("media_server_integration_id").eq(integration.id) & col("enabled").eq(true),
        "No enabled networks found for this integration",
        &format!("{}-networks-epg.xml", integration.name),
    )
    .await
}

/// `single()`: one enabled network, an on-demand broadcast asked to start first.
pub(super) async fn single(request: &Request, network: &BroadcastNetwork) -> laravel::Result<Response> {
    if !network.enabled {
        return Ok(exceptions::abort(request, 404, "Network is disabled"));
    }
    if network.broadcast_enabled
        && network.broadcast_requested
        && network.broadcast_on_demand
        && !network.is_broadcasting()
    {
        ControlNetworkBroadcast {
            network_id: network.id,
            action: "start_on_connection".into(),
            uuid: network.uuid.map(|uuid| uuid.to_string()),
            notify: false,
        }
        .dispatch()
        .await?;
    }
    let root = crate::http::root_url(request);
    let row = NetworkRow::listed(col("id").eq(network.id)).await?;
    let Some(row) = row.into_iter().next() else {
        return Ok(exceptions::abort(request, 404, "Network is disabled"));
    };
    let body = format!(
        "#EXTM3U x-tvg-url=\"{root}/network/{}/epg.xml\"\n{}",
        network.uuid_string(),
        row.entry(&root, &root, true)
    );
    Ok(m3u_response(body, &format!("{}.m3u", network.name)))
}

/// The programme on now (`start_time <= now < end_time`).
async fn current_programme(network_id: i64) -> laravel::Result<Option<NetworkProgramme>> {
    let settings = crate::support::settings::GeneralSettings::load().await?;
    let now = app_time::column(app_time::instant(), &settings.timezone());
    NetworkProgramme::query()
        .filter(
            NetworkProgramme::network_id.eq(network_id)
                & NetworkProgramme::start_time.le(now)
                & NetworkProgramme::end_time.gt(now),
        )
        .first()
        .await
}

/// `getCurrentOffsetSeconds()`.
fn offset_seconds(programme: &NetworkProgramme, timezone: &laravel::time::tz::TimeZone) -> i64 {
    let now = app_time::instant().as_second();
    let at = |time: laravel::time::civil::DateTime| {
        time.to_zoned_datetime(timezone.clone())
            .map_or(0, |zoned| zoned.timestamp().as_second())
    };
    let (start, end) = (at(programme.start_time), at(programme.end_time));
    if now < start {
        0
    } else if now > end {
        i64::from(programme.duration_seconds)
    } else {
        now - start
    }
}

/// A programme's content row: an episode's or a channel's columns the stream reads.
struct Content {
    kind: &'static str,
    title: Option<String>,
    item_id: Option<String>,
    info: Value,
}

async fn content(programme: &NetworkProgramme) -> laravel::Result<Option<Content>> {
    let id = programme.contentable_id;
    match programme.contentable_type.as_str() {
        "App\\Models\\Episode" => {
            let row = laravel::db::table("episodes")
                .select(["title", "source_episode_id", "info"])
                .filter(col("id").eq(id))
                .first::<(Option<String>, Option<i64>, Option<laravel::db::Json<Value>>)>()
                .await?;
            Ok(row.map(|(title, source, info)| {
                let info = info.map_or(Value::Null, |info| info.0);
                Content {
                    kind: "Episode",
                    title,
                    item_id: source
                        .map(|source| source.to_string())
                        .or_else(|| info_item_id(&info, &Value::Null)),
                    info,
                }
            }))
        }
        "App\\Models\\Channel" => {
            let row = laravel::db::table("channels")
                .select(["name", "title", "info", "movie_data"])
                .filter(col("id").eq(id))
                .first::<(
                    Option<String>,
                    Option<String>,
                    Option<laravel::db::Json<Value>>,
                    Option<laravel::db::Json<Value>>,
                )>()
                .await?;
            Ok(row.map(|(name, title, info, movie_data)| {
                let info = info.map_or(Value::Null, |info| info.0);
                let movie_data = movie_data.map_or(Value::Null, |data| data.0);
                Content {
                    kind: "Channel",
                    title: name.or(title),
                    item_id: info_item_id(&info, &movie_data),
                    info,
                }
            }))
        }
        _ => Ok(None),
    }
}

/// `getMediaServerItemId()` past the source ids: the info's media server id, else the movie
/// data's id.
fn info_item_id(info: &Value, movie_data: &Value) -> Option<String> {
    info.get("media_server_id")
        .filter(|id| !id.is_null())
        .or_else(|| {
            movie_data
                .get("movie_data")
                .and_then(|data| data.get("id"))
                .filter(|id| !id.is_null())
        })
        .map(php_json::to_string)
}

/// `stream()`: the current programme's content from the media server, through the proxy,
/// seeking to where the schedule is.
pub(super) async fn stream(
    request: &Request,
    network: &BroadcastNetwork,
    container: &str,
) -> laravel::Result<Response> {
    if !network.enabled {
        return Ok(exceptions::abort(request, 404, "Network is disabled"));
    }
    if !network.is_broadcasting() {
        return Ok(exceptions::abort(request, 503, "No active broadcast"));
    }
    let Some(programme) = current_programme(network.id).await? else {
        return Ok(exceptions::abort(request, 404, "No content currently scheduled"));
    };
    let Some(content) = content(&programme).await? else {
        return Ok(exceptions::abort(request, 404, "Programme content not found"));
    };

    let mut integration = match network.media_server_integration_id {
        Some(id) => Integration::query().filter(Integration::id.eq(id)).first().await?,
        None => None,
    };
    if integration.is_none() {
        // `getIntegrationIdFromContent()`: the id in the cover's media server URL
        static COVER: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"/media-server/(\d+)/").expect("valid"));
        let cover = ["cover_big", "movie_image"]
            .iter()
            .find_map(|key| content.info.get(*key).filter(|value| !value.is_null()))
            .map(php_json::to_string);
        if let Some(id) = cover
            .as_deref()
            .and_then(|cover| COVER.captures(cover))
            .map(|captures| numbers::int(&captures[1]))
        {
            integration = Integration::query().filter(Integration::id.eq(id)).first().await?;
        }
    }
    let Some(integration) = integration else {
        return Ok(exceptions::abort(
            request,
            404,
            "No media server integration configured",
        ));
    };
    let Some(item_id) = content.item_id.clone() else {
        return Ok(exceptions::abort(request, 404, "Content has no media server item ID"));
    };

    let stream = super::stream::stream_request(request).await?;
    let offset_ticks = offset_seconds(&programme, &stream.timezone) * 10_000_000;
    let jellyfin = integration.kind == "jellyfin";
    let api_key = integration.api_key.clone().unwrap_or_default();
    let mut params = vec![
        ("static".to_owned(), "true".to_owned()),
        (if jellyfin { "ApiKey" } else { "api_key" }.to_owned(), api_key.clone()),
    ];
    if offset_ticks > 0
        && !crate::http::input::Input::new(request.uri().query().unwrap_or(""), None, &[], true).has("noSeek")
    {
        params.push(("StartTimeTicks".to_owned(), offset_ticks.to_string()));
    }
    let url = format!(
        "{}/Videos/{item_id}/stream.{container}?{}",
        integration.base_url(),
        crate::proxy::media_server::http_build_query(&params)
    );
    tracing::debug!(
        network_id = network.id,
        network_name = network.name,
        programme_id = programme.id,
        content_title = programme.title,
        item_id,
        container,
        "Streaming network content"
    );
    // The Jellyfin URL carries its own key; Jellyfin 12 rejects a second auth mechanism
    let headers = if jellyfin {
        Vec::new()
    } else {
        vec![json!({"header": "X-Emby-Token", "value": api_key})]
    };
    let mut metadata = Map::new();
    metadata.insert("type".into(), json!("network"));
    metadata.insert("network_id".into(), json!(network.id.to_string()));
    metadata.insert("programme_id".into(), json!(programme.id.to_string()));
    let proxy_url = crate::proxy::streams::direct_stream_url(&stream, &url, &headers, metadata).await?;
    Ok(crate::http::response::redirect(&proxy_url, None))
}

/// `nowPlaying()`.
pub(super) async fn now_playing(request: &Request, network: &BroadcastNetwork) -> laravel::Result<Response> {
    if !network.enabled {
        return Ok(exceptions::abort(request, 404, "Network is disabled"));
    }
    let Some(programme) = current_programme(network.id).await? else {
        return Ok(crate::http::response::php_json(
            200,
            &json!({
                "status": "off_air",
                "message": "No content currently scheduled",
            }),
        ));
    };
    let settings = crate::support::settings::GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let content = content(&programme).await?;
    let iso = |time: laravel::time::civil::DateTime| {
        time.to_zoned_datetime(timezone.clone())
            .map(|zoned| zoned.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
            .unwrap_or_default()
    };
    let channel_number = network_channel_number(network.id).await?;
    Ok(crate::http::response::php_json(
        200,
        &json!({
            "status": "on_air",
            "network": {
                "id": network.id,
                "name": network.name,
                "channel_number": channel_number,
            },
            "programme": {
                "title": programme.title,
                "start_time": iso(programme.start_time),
                "end_time": iso(programme.end_time),
                "duration_seconds": programme.duration_seconds,
                "elapsed_seconds": offset_seconds(&programme, &timezone),
                // Carbon 3's `$end->diffInSeconds($now)` is signed, negative while it's on
                "remaining_seconds": 0,
            },
            "content": {
                "type": content.as_ref().map(|content| content.kind),
                "title": content.and_then(|content| content.title).unwrap_or_else(|| "Unknown".into()),
            },
        }),
    ))
}

async fn network_channel_number(id: i64) -> laravel::Result<Option<i32>> {
    Ok(laravel::db::table("networks")
        .select(["channel_number"])
        .filter(col("id").eq(id))
        .first::<(Option<i32>,)>()
        .await?
        .and_then(|(number,)| number))
}
