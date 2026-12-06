//! A playlist's M3U and HDHomeRun outputs (`PlaylistGenerateController`).

use futures_util::{StreamExt, TryStreamExt};
use laravel::db::sqlx::Row;
use laravel::db::{self, col};
use laravel::http::{HeaderValue, Streamed, header};
use laravel::prelude::*;
use serde::Serialize;

use super::query::Query;
use super::response::php_json;
use crate::playlist::output::channels::{self, Sql, Vod};
use crate::playlist::output::m3u::{self, Environment, Sources};
use crate::playlist::output::numbering::Sequence;
use crate::playlist::output::{self, Kind, Playlist, auth};
use crate::support::json::json_encode_ascii;
use crate::support::settings::GeneralSettings;
use crate::support::url::rawurlencode;
use crate::support::xml;

pub(super) fn routes(router: &mut Router) {
    router.get("/{uuid}/playlist.m3u", m3u_playlist);
    router.get("/{uuid}/hdhr", |Params(uuid): Params<String>, request: Request| {
        hdhr_overview(uuid, None, request)
    });
    router.get(
        "/{uuid}/hdhr/{username}/{password}",
        |Params((uuid, username, password)): Params<(String, String, String)>, request: Request| {
            hdhr_overview(uuid, Some((username, password)), request)
        },
    );
    router.get(
        "/{uuid}/hdhr/device.xml",
        |Params(uuid): Params<String>, request: Request| device_xml(uuid, None, request),
    );
    router.get(
        "/{uuid}/hdhr/{username}/{password}/device.xml",
        |Params((uuid, username, password)): Params<(String, String, String)>, request: Request| {
            device_xml(uuid, Some((username, password)), request)
        },
    );
    router.get(
        "/{uuid}/hdhr/discover.json",
        |Params(uuid): Params<String>, request: Request| discover(uuid, None, request),
    );
    router.get(
        "/{uuid}/hdhr/{username}/{password}/discover.json",
        |Params((uuid, username, password)): Params<(String, String, String)>, request: Request| {
            discover(uuid, Some((username, password)), request)
        },
    );
    router.get(
        "/{uuid}/hdhr/lineup.json",
        |Params(uuid): Params<String>, request: Request| lineup(uuid, None, request),
    );
    router.get(
        "/{uuid}/hdhr/{username}/{password}/lineup.json",
        |Params((uuid, username, password)): Params<(String, String, String)>, request: Request| {
            lineup(uuid, Some((username, password)), request)
        },
    );
}

#[derive(Serialize)]
struct Error {
    #[serde(rename = "Error")]
    error: &'static str,
}

fn error(status: u16, message: &'static str) -> Response {
    php_json(status, &Error { error: message })
}

/// The request's playlist, settings and URLs; `Err` is the response to send instead.
async fn load(uuid: &str, request: &Request) -> laravel::Result<Result<(Playlist, Environment), Response>> {
    let Some(playlist) = output::resolve(uuid).await? else {
        return Ok(Err(error(404, "Playlist Not Found")));
    };
    let settings = GeneralSettings::load().await?;
    let environment = Environment::new(super::root_url(request), settings);
    Ok(Ok((playlist, environment)))
}

/// `GET /{uuid}/playlist.m3u`.
pub(super) async fn m3u_playlist(Params(uuid): Params<String>, request: Request) -> laravel::Result<Response> {
    let (playlist, environment) = match load(&uuid, &request).await? {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return network_playlist(playlist, environment).await;
    }
    if !playlist.m3u_enabled {
        return Ok(error(403, "Output disabled"));
    }

    let query = Query::from_request(&request);
    let now = crate::support::app_time::now(&environment.settings.timezone());
    let (authorized, used) = auth::resolve(&playlist, query.get("username"), query.get("password"), now).await?;
    if !authorized {
        return Ok(error(401, "Unauthorized"));
    }

    let can_use_proxy = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
    let proxy_enabled = if query.has("proxy") {
        query.get("proxy") == Some("true")
    } else {
        playlist.enable_proxy
    } && can_use_proxy;

    let (username, password) = m3u::stream_credentials(&playlist, used.as_ref());
    let body = m3u::Request {
        playlist,
        environment,
        proxy_enabled,
        username,
        password,
    };
    let streamed = Streamed::channel(|sender| async move {
        m3u::write(body, |chunk| {
            let sender = sender.clone();
            async move { sender.send(chunk).await }
        })
        .await
    })
    .content_type("audio/x-mpegurl")
    .with_header("Access-Control-Allow-Origin", "*")
    .with_header("Cache-Control", "no-cache, must-revalidate")
    .with_header("Pragma", "no-cache");
    Ok(Response::new(streamed))
}

/// A network playlist's M3U (`generateNetworkPlaylist()`): its enabled networks. Neither the
/// M3U switch nor any login applies.
async fn network_playlist(playlist: Playlist, environment: Environment) -> laravel::Result<Response> {
    let mut sql = Sql::default();
    sql.push("select \"id\", \"name\", \"channel_number\", \"logo\", \"group_name\", \"uuid\"::text as \"uuid\", \"broadcast_enabled\", \"broadcast_started_at\" is not null and \"broadcast_pid\" is not null as \"broadcasting\", \"broadcast_requested\" from \"networks\" where \"networks\".\"network_playlist_id\" = ")
        .int(playlist.id)
        .push(" and \"networks\".\"network_playlist_id\" is not null and \"enabled\" = ")
        .bool(true)
        .push(" order by \"channel_number\" asc, \"name\" asc");
    let networks: Vec<NetworkRow> = channels::rows(sql, |row| {
        Ok(NetworkRow {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            channel_number: row.try_get("channel_number")?,
            logo: row.try_get("logo")?,
            group_name: row.try_get("group_name")?,
            uuid: row.try_get("uuid")?,
            broadcast_enabled: row.try_get::<Option<bool>, _>("broadcast_enabled")?.unwrap_or(false),
            broadcasting: row.try_get::<Option<bool>, _>("broadcasting")?.unwrap_or(false),
            broadcast_requested: row.try_get::<Option<bool>, _>("broadcast_requested")?.unwrap_or(false),
        })
    })
    .await?
    .try_collect()
    .await?;

    if networks.is_empty() {
        let mut response = Response::new("#EXTM3U\n# No networks assigned to this playlist\n");
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/x-mpegurl"));
        return Ok(response);
    }

    let root = environment.root_url.clone();
    let mut body = format!("#EXTM3U x-tvg-url=\"{root}/{}/epg.xml\"\n", playlist.uuid);
    for network in networks {
        let uuid = network.uuid.unwrap_or_default();
        // Network::getStreamUrlAttribute(): HLS while broadcasting (or asked to), else TS
        let stream_url = if network.broadcast_enabled && (network.broadcasting || network.broadcast_requested) {
            format!("{root}/network/{uuid}/live.m3u8")
        } else {
            format!("{root}/network/{uuid}/stream.ts")
        };
        let number = network
            .channel_number
            .map_or_else(|| network.id.to_string(), |number| number.to_string());
        let logo = network
            .logo
            .unwrap_or_else(|| format!("{}/placeholder.png", environment.base_url));
        let group = network
            .group_name
            .filter(|group| m3u::php_truthy(group))
            .unwrap_or_else(|| "Networks".into());
        let name = network.name;
        body.push_str(&format!(
            "#EXTINF:-1 tvg-chno=\"{number}\" tvg-id=\"network-{}\" tvg-name=\"{name}\" tvg-logo=\"{logo}\" group-title=\"{group}\",{name}\n{stream_url}\n",
            network.id
        ));
    }
    let disposition = format!("inline; filename=\"{}.m3u\"", playlist.name);
    let streamed = Streamed::new(futures_util::stream::once(async move { body }))
        .content_type("audio/x-mpegurl")
        .with_header("Cache-Control", "no-cache, no-store, must-revalidate");
    let mut response = Response::new(streamed);
    if let Ok(value) = HeaderValue::from_bytes(disposition.as_bytes()) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

struct NetworkRow {
    id: i64,
    name: String,
    channel_number: Option<i32>,
    logo: Option<String>,
    group_name: Option<String>,
    uuid: Option<String>,
    broadcast_enabled: bool,
    broadcasting: bool,
    broadcast_requested: bool,
}

/// The playlist for an HDHomeRun request, once its output is on.
async fn hdhr_playlist(uuid: &str, request: &Request) -> laravel::Result<Result<(Playlist, Environment), Response>> {
    let (playlist, environment) = match load(uuid, request).await? {
        Ok(found) => found,
        Err(response) => return Ok(Err(response)),
    };
    if !playlist.hdhr_enabled {
        return Ok(Err(error(403, "Output disabled")));
    }
    Ok(Ok((playlist, environment)))
}

/// The credentials an HDHomeRun request sent: in its path, else its query.
fn hdhr_credentials(path: &Option<(String, String)>, request: &Request) -> (Option<String>, Option<String>) {
    let query = Query::from_request(request);
    match path {
        Some((username, password)) => (Some(username.clone()), Some(password.clone())),
        None => (
            query.get("username").map(str::to_owned),
            query.get("password").map(str::to_owned),
        ),
    }
}

/// `GET /{uuid}/hdhr[/{username}/{password}]` (`hdhrOverview()`): the page on adding the
/// tuner to Plex, `resources/views/hdhr.blade.php` (copied beside this file, as the Docker
/// build sees only `src`) with its three echoes filled in.
async fn hdhr_overview(uuid: String, path: Option<(String, String)>, request: Request) -> laravel::Result<Response> {
    let (playlist, environment) = match hdhr_playlist(&uuid, &request).await? {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    let (username, password) = hdhr_credentials(&path, &request);
    let now = crate::support::app_time::now(&environment.settings.timezone());
    let (authorized, _) = auth::resolve(&playlist, username.as_deref(), password.as_deref(), now).await?;
    if !authorized {
        return Ok(error(401, "Unauthorized"));
    }
    let Some((hdhr, epg)) = overview_urls(&playlist, &environment.root_url, now).await? else {
        return Ok(super::response::editor(&request));
    };
    let body = include_str!("hdhr.blade.php")
        .replacen("{{ $playlist->name }}", &xml::escape_html(&playlist.name), 1)
        .replacen(
            "{{ \\App\\Facades\\PlaylistFacade::getUrls($playlist)['hdhr'] }}",
            &xml::escape_html(hdhr.as_deref().unwrap_or_default()),
            1,
        )
        .replacen(
            "{{ \\App\\Facades\\PlaylistFacade::getUrls($playlist)['epg'] }}",
            &xml::escape_html(epg.as_deref().unwrap_or_default()),
            1,
        );
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    Ok(response)
}

/// The `hdhr` and `epg` URLs of `PlaylistService::getUrls()`. The HDHR one carries the output
/// login in its path (the EPG one carries none). With short URLs on, each is its short URL
/// (`None` when the playlist has none of that type). `None` overall when a short URL's key
/// would make PHP fail (an array or a float, say).
async fn overview_urls(
    playlist: &Playlist,
    root: &str,
    now: laravel::time::Timestamp,
) -> laravel::Result<Option<(Option<String>, Option<String>)>> {
    let credentials = auth::output_credentials(playlist, now).await?;
    let auth_path = credentials
        .as_ref()
        .map(|used| format!("/{}/{}", rawurlencode(&used.username), rawurlencode(&used.password)))
        .unwrap_or_default();

    let (enabled, short_urls) = db::table(playlist.kind.table())
        .select(["short_urls_enabled", "short_urls"])
        .filter(col("id").eq(playlist.id))
        .first::<(Option<bool>, Option<serde_json::Value>)>()
        .await?
        .unwrap_or_default();

    if enabled == Some(true) {
        // `collect($playlist->short_urls)->keyBy('type')`: the last of each type
        let items = output::items(short_urls.as_ref());
        let short = |kind: &str, tail: &str| -> Option<Option<String>> {
            let Some(item) = items
                .iter()
                .rev()
                .find(|item| item.get("type").and_then(serde_json::Value::as_str) == Some(kind))
            else {
                return Some(None);
            };
            let key = match item.get("key") {
                Some(serde_json::Value::String(key)) => key.clone(),
                Some(serde_json::Value::Number(key)) if key.is_i64() || key.is_u64() => key.to_string(),
                Some(serde_json::Value::Bool(true)) => "1".into(),
                Some(serde_json::Value::Bool(false) | serde_json::Value::Null) => String::new(),
                _ => return None,
            };
            Some(Some(url_to(root, &format!("/s/{key}{tail}"))))
        };
        // The M3U and zipped EPG keys are read too, so theirs can fail PHP as well
        let (Some(_), Some(hdhr), Some(epg), Some(_)) = (
            short("m3u", ""),
            short("hdhr", &auth_path),
            short("epg", ""),
            short("epg_zip", ""),
        ) else {
            return Ok(None);
        };
        return Ok(Some((hdhr, epg)));
    }

    let uuid = &playlist.uuid;
    Ok(Some((
        Some(format!("{root}/{uuid}/hdhr{auth_path}")),
        Some(format!("{root}/{uuid}/epg.xml")),
    )))
}

/// Laravel's `url($path)` for a relative path: its query string kept apart, slashes trimmed
/// from both ends, and joined to the root.
fn url_to(root: &str, path: &str) -> String {
    let (path, query) = path.find('?').map_or((path, ""), |at| path.split_at(at));
    let joined = format!("{root}/{}", path.trim_matches('/'));
    format!("{}{query}", joined.trim_matches('/'))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct DeviceInfo {
    #[serde(rename = "DeviceID")]
    device_id: String,
    friendly_name: String,
    model_number: &'static str,
    firmware_name: &'static str,
    firmware_version: &'static str,
    device_auth: &'static str,
    #[serde(rename = "BaseURL")]
    base_url: String,
    #[serde(rename = "LineupURL")]
    lineup_url: String,
    tuner_count: i64,
}

/// `getDeviceInfo()`.
async fn device_info(
    playlist: &Playlist,
    environment: &Environment,
    path: &Option<(String, String)>,
    request: &Request,
) -> laravel::Result<DeviceInfo> {
    let (username, password) = hdhr_credentials(path, request);
    let now = crate::support::app_time::now(&environment.settings.timezone());
    let (_, used) = auth::resolve(playlist, username.as_deref(), password.as_deref(), now).await?;

    let tuner_count = i64::from(playlist.streams.unwrap_or(0)).max(1);
    let base_url = format!("{}/{}/hdhr", environment.base_url, playlist.uuid);
    let auth_path = used
        .map(|used| format!("/{}/{}", rawurlencode(&used.username), rawurlencode(&used.password)))
        .unwrap_or_default();
    Ok(DeviceInfo {
        device_id: playlist.uuid.chars().take(8).collect(),
        friendly_name: format!("{} HDHomeRun", playlist.name),
        model_number: "HDHR5-4K",
        firmware_name: "hdhomerun5_firmware_20240425",
        firmware_version: "20240425",
        device_auth: "test_auth_token",
        lineup_url: format!("{base_url}{auth_path}/lineup.json"),
        base_url: format!("{base_url}{auth_path}"),
        tuner_count,
    })
}

/// `GET /{uuid}/hdhr[/{username}/{password}]/device.xml`.
async fn device_xml(uuid: String, path: Option<(String, String)>, request: Request) -> laravel::Result<Response> {
    let (playlist, environment) = match hdhr_playlist(&uuid, &request).await? {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    let info = device_info(&playlist, &environment, &path, &request).await?;
    let fields = [
        ("DeviceID", info.device_id),
        ("FriendlyName", info.friendly_name),
        ("ModelNumber", info.model_number.into()),
        ("FirmwareName", info.firmware_name.into()),
        ("FirmwareVersion", info.firmware_version.into()),
        ("DeviceAuth", info.device_auth.into()),
        ("BaseURL", info.base_url),
        ("LineupURL", info.lineup_url),
        ("TunerCount", info.tuner_count.to_string()),
    ];
    let xml: String = fields
        .iter()
        .map(|(key, value)| format!("<{key}>{}</{key}>", xml::escape(value)))
        .collect();
    let mut response = Response::new(format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><root>{xml}</root>"));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"));
    Ok(response)
}

/// `GET /{uuid}/hdhr[/{username}/{password}]/discover.json`.
async fn discover(uuid: String, path: Option<(String, String)>, request: Request) -> laravel::Result<Response> {
    let (playlist, environment) = match hdhr_playlist(&uuid, &request).await? {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    let info = device_info(&playlist, &environment, &path, &request).await?;
    Ok(php_json(200, &info))
}

#[derive(Serialize)]
struct LineupEntry {
    #[serde(rename = "GuideNumber")]
    guide_number: String,
    #[serde(rename = "GuideName")]
    guide_name: Option<String>,
    #[serde(rename = "URL")]
    url: String,
}

/// `GET /{uuid}/hdhr[/{username}/{password}]/lineup.json`: the channels as a JSON array.
async fn lineup(uuid: String, path: Option<(String, String)>, request: Request) -> laravel::Result<Response> {
    let (playlist, environment) = match hdhr_playlist(&uuid, &request).await? {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    let (username, password) = hdhr_credentials(&path, &request);
    let now = crate::support::app_time::now(&environment.settings.timezone());
    let (authorized, used) = auth::resolve(&playlist, username.as_deref(), password.as_deref(), now).await?;
    if !authorized {
        return Ok(error(401, "Unauthorized"));
    }
    // The login goes into the stream URLs as it is (not encoded)
    let (username, password) = match used {
        Some(used) => (used.username, used.password),
        None => (
            playlist
                .owner
                .as_ref()
                .map(|owner| owner.name.clone())
                .unwrap_or_default(),
            playlist.uuid.clone(),
        ),
    };

    let streamed = Streamed::channel(|sender| async move {
        let can_use_proxy = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
        let proxy_enabled = can_use_proxy && playlist.enable_proxy;
        let media_flow_rewrite = environment.media_flow_rewrite();
        let base_url = environment.base_url.clone();
        let use_internal_format = !(m3u::xtream_format_disabled_globally() || playlist.disable_m3u_xtream_format);
        let custom = channels::is_custom_context(&playlist);
        let mut sequence = Sequence::new(&playlist.numbering);
        let mut sources = Sources::default();

        sender.send("[").await?;
        let mut first = true;
        let mut rows = channels::stream(&playlist, Vod::PerPlaylist).await?;
        while let Some(channel) = rows.next().await {
            let channel = channel?;
            let source = sources.get(channel.playlist_id).await?;
            let (channel_proxy, media_flow) = m3u::channel_proxy(
                &channel,
                source.as_ref(),
                proxy_enabled,
                can_use_proxy,
                media_flow_rewrite,
            );
            let mut url = m3u::channel_url(&channel, &playlist, &mut sources).await?;
            let number = sequence.next(m3u::own_number(&channel, custom));
            let tvg_id = m3u::tvg_id(&channel, playlist.numbering.id_channel_by, number.as_ref());
            let mut extension = m3u::url_extension(&url, source.as_ref());
            if use_internal_format || source.as_ref().is_some_and(m3u::SourcePlaylist::uses_profile_redirect) {
                let mut kind = "live";
                if channel.is_vod {
                    kind = "movie";
                    extension = channel.container_extension.clone().unwrap_or_else(|| "mkv".into());
                } else if channel_proxy {
                    extension = m3u::proxy_output_format(source.as_ref(), &playlist);
                }
                url = format!("{base_url}/{kind}/{username}/{password}/{}.{extension}", channel.id);
            } else if media_flow {
                url = environment.media_flow_url(&url);
            }
            let entry = LineupEntry {
                guide_number: tvg_id,
                guide_name: channel.title_custom.clone().or_else(|| channel.title.clone()),
                url: url.trim_end_matches('.').to_owned(),
            };
            let separator = if first { "" } else { "," };
            first = false;
            sender.send(format!("{separator}{}", json_encode_ascii(&entry))).await?;
        }
        sender.send("]").await?;
        Ok(())
    })
    .content_type("application/json");
    Ok(Response::new(streamed))
}

#[cfg(test)]
mod tests {
    use super::url_to;

    #[test]
    fn joins_paths_like_laravels_url() {
        let root = "http://editor.test:36400";
        assert_eq!(
            url_to(root, "/s/abc/user/pass"),
            "http://editor.test:36400/s/abc/user/pass"
        );
        assert_eq!(url_to(root, "/s/abc//"), "http://editor.test:36400/s/abc");
        assert_eq!(url_to(root, "/s/a?b/c"), "http://editor.test:36400/s/a?b/c");
        assert_eq!(url_to(root, "/s/"), "http://editor.test:36400/s");
    }
}
