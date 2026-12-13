//! The Xtream stream routes (`XtreamStreamController`): `/live/`, `/movie/`, `/series/` and
//! `/timeshift/` URLs, and the prefix-less `/{username}/{password}/{id}` fallback. Each
//! authenticates the credentials in the path, checks the stream belongs to the playlist,
//! then redirects to the proxy, a cached copy, or the provider.

use laravel::db::{self, col};
use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::http::response::{editor, expects_json, php_json, redirect};
use crate::models::{OutputPlaylistAlias, PlaylistAuth};
use crate::playlist::output::channels;
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind, Playlist, has_expired};
use crate::proxy::controller::{self, ClientProfile, Played, ProxyCall};
use crate::proxy::playlist::{Pool, Streaming};
use crate::proxy::source::{self, StreamChannel, StreamEpisode};
use crate::proxy::streams::StreamRequest;
use crate::proxy::timeshift::{self, CatchupChannel};
use crate::proxy::{cached, failover_repair, media_source, profiles};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, numbers};

/// `TIMESHIFT_DIRECT_REDIRECT_MAX_AGE`.
const TIMESHIFT_DIRECT_REDIRECT_MAX_AGE: u32 = 3600;

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/live/{username}/{password}/{stream}",
        |Params(path): Params<(String, String, String)>, request: Request| entry(request, path, Kind_::Live),
    );
    router.get(
        "/movie/{username}/{password}/{stream}",
        |Params(path): Params<(String, String, String)>, request: Request| entry(request, path, Kind_::Vod),
    );
    router.get(
        "/series/{username}/{password}/{stream}",
        |Params(path): Params<(String, String, String)>, request: Request| entry(request, path, Kind_::Series),
    );
    router.get(
        "/timeshift/{username}/{password}/{duration}/{date}/{stream}",
        |Params((username, password, duration, date, stream)): Params<(String, String, String, String, String)>,
         request: Request| timeshift_entry(request, username, password, duration, date, stream),
    );
    router.get(
        "/{username}/{password}/{stream}",
        |Params(path): Params<(String, String, String)>, request: Request| entry(request, path, Kind_::Direct),
    );
    router.get(
        "/proxy/ts/stream/{uuid}",
        |Params(uuid): Params<String>, request: Request| dispatcharr_stream(request, uuid),
    );
}

/// The `/{username}/{password}/{stream}` route for a path another route's method left to it.
pub(super) async fn direct_route(request: Request) -> laravel::Result<Response> {
    let segments: Vec<String> = request
        .uri()
        .path()
        .trim_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect();
    let [username, password, stream] = <[String; 3]>::try_from(segments).unwrap_or_default();
    entry(request, (username, password, stream), Kind_::Direct).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind_ {
    Live,
    Vod,
    Series,
    Direct,
}

/// `{streamId}.{format?}`: the id runs up to the first dot (Symfony's default requirement
/// before a `.` separator); none when the id is empty.
fn split_stream(segment: &str) -> Option<(String, Option<String>)> {
    match segment.split_once('.') {
        Some((id, format)) if !id.is_empty() => {
            Some((id.to_owned(), Some(format.to_owned()).filter(|f| !f.is_empty())))
        }
        Some(_) => None,
        None if segment.is_empty() => None,
        None => Some((segment.to_owned(), None)),
    }
}

/// The request's context for the proxy path, before the routes add their fields.
async fn stream_request(request: &Request) -> laravel::Result<StreamRequest> {
    let settings = GeneralSettings::load().await?;
    let root_url = crate::http::root_url(request);
    let environment = Environment::new(root_url.clone(), settings.clone());
    Ok(StreamRequest {
        input: super::xtream::input(request),
        ip: Some(request.ip().to_string()),
        user_agent: request.header("user-agent").map(str::to_owned),
        root_url,
        scheme_and_host: crate::http::scheme_and_host(request),
        base_url: environment.base_url,
        timezone: settings.timezone(),
        settings,
        requested_channel_id: None,
        requested_episode_id: None,
    })
}

fn error(status: u16, message: &str) -> Response {
    php_json(status, &json!({ "error": message }))
}

/// The page the editor renders for `abort(503)` on these routes (its maintenance view), or
/// Laravel's JSON for a client that wants JSON.
fn unavailable(request: &Request, message: &str) -> Response {
    if expects_json(request) {
        // Laravel renders an HTTP exception's JSON pretty-printed
        return super::xtream::pretty_json(503, &json!({ "message": message }));
    }
    let logo = format!("{}/logo.png", crate::http::root_url(request));
    let body = MAINTENANCE_VIEW.replace("{{logo}}", &logo.replace('&', "&amp;").replace('"', "&quot;"));
    let mut response = Response::new(body).with_status(StatusCode::SERVICE_UNAVAILABLE);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

/// `resources/views/errors/503.blade.php`.
const MAINTENANCE_VIEW: &str = r#"<!DOCTYPE html>
<html>
<head>
    <title>Maintenence mode</title>
    <link href="https://unpkg.com/tailwindcss@^2/dist/tailwind.min.css" rel="stylesheet" />
</head>
<body>
    <div class="flex h-screen items-center justify-center bg-gray-900">
        <div class="text-center">
            <img src="{{logo}}" alt="Logo" class="mx-auto mb-6 w-14" />
            <p class="m-6 text-xl font-medium text-gray-500">
                App is currently in maintenence mode, please check back shortly...
            </p>
        </div>
    </div>
</body>
</html>
"#;

/// A stream request's end, as a response. An uncaught error goes back to the editor, which
/// renders its own error page for the same request.
fn respond(request: &Request, played: Played) -> Response {
    match played {
        Played::Redirect { url, max_age } => redirect(&url, max_age),
        Played::Json(status, body) => php_json(status, &body),
        Played::Unavailable(message) => unavailable(request, message),
        Played::NotFound => editor(request),
        Played::Error(error) => {
            tracing::error!("Stream request failed: {error}");
            editor(request)
        }
    }
}

/// `findAuthenticatedPlaylistAndStreamModel()`'s login: a Playlist Auth's playlist, else the
/// owner's default login, else an unexpired alias's own login.
async fn authenticate(
    username: &str,
    password: &str,
    now: laravel::time::Timestamp,
) -> laravel::Result<Option<(Playlist, Option<PlaylistAuth>)>> {
    let auth = PlaylistAuth::query()
        .filter(
            PlaylistAuth::username.eq(username) & PlaylistAuth::password.eq(password) & PlaylistAuth::enabled.eq(true),
        )
        .first()
        .await?
        .filter(|auth| !has_expired(auth.expires_at, now));
    if let Some(auth) = auth
        && let Some(playlist) = crate::xtream::login::assigned_playlist(auth.id).await?
    {
        return Ok(Some((playlist, Some(auth))));
    }
    if let Some(playlist) = crate::xtream::login::default_login(username, password).await? {
        return Ok(Some((playlist, None)));
    }
    let aliases = OutputPlaylistAlias::query()
        .filter(OutputPlaylistAlias::username.eq(username) & OutputPlaylistAlias::password.eq(password))
        .get()
        .await?;
    for alias in aliases {
        if !has_expired(alias.expires_at, now)
            && let Some(playlist) = output::find(Kind::Alias, alias.id).await?
        {
            return Ok(Some((playlist, None)));
        }
    }
    Ok(None)
}

/// `getValidatedStreamFromPlaylist()` for a channel: enabled, and one of the playlist's.
async fn playlist_channel(playlist: &Playlist, stream_id: &str) -> laravel::Result<Option<StreamChannel>> {
    let Some(id) = numeric_id(stream_id) else {
        return Ok(None);
    };
    let found = channels::related(playlist)
        .await?
        .filter(col("channels.id").eq(id) & col("enabled").eq(true))
        .value::<i64>("channels.id")
        .await?;
    match found {
        Some(id) => StreamChannel::find(id, true).await,
        None => Ok(None),
    }
}

/// `getValidatedStreamFromPlaylist()` for an episode: its series enabled and the playlist's.
async fn playlist_episode(playlist: &Playlist, stream_id: &str) -> laravel::Result<Option<StreamEpisode>> {
    let Some(id) = numeric_id(stream_id) else {
        return Ok(None);
    };
    let Some(episode) = StreamEpisode::find(id).await? else {
        return Ok(None);
    };
    let series = db::table("seasons")
        .join("series", col("series.id").eq(col("seasons.series_id")))
        .select(["series.id", "series.enabled"])
        .filter(col("seasons.id").eq(episode.row.season_id))
        .first::<(i64, Option<bool>)>()
        .await?;
    let Some((series_id, Some(true))) = series else {
        return Ok(None);
    };
    let custom = channels::is_custom_context(playlist);
    let listed = crate::xtream::streams_series_relation(playlist, custom)
        .await?
        .filter(col("series.id").eq(series_id))
        .exists()
        .await?;
    Ok(listed.then_some(episode))
}

/// A path id as the database compares it: a whole number (an id like `1e3` reads as 1000).
fn numeric_id(stream_id: &str) -> Option<i64> {
    numbers::numeric(stream_id).map(|value| value as i64)
}

fn is_numeric(stream_id: &str) -> bool {
    numbers::numeric(stream_id).is_some()
}

/// `applyClientStreamProfile()`: `?profile=` validated for the login.
fn client_profile(input: &crate::http::input::Input, auth: Option<&PlaylistAuth>) -> Option<ClientProfile> {
    let requested = input
        .get("profile")
        .filter(|value| !value.is_null())
        .map(php::to_string)?;
    if requested.is_empty() {
        return None;
    }
    if requested == "none" || requested == "0" {
        return Some(ClientProfile::Direct);
    }
    if !is_numeric(&requested) {
        return None;
    }
    let id = numbers::int(&requested);
    if let Some(auth) = auth
        && !allows_profile(auth, id)
    {
        return None;
    }
    Some(ClientProfile::Id(id))
}

/// `PlaylistAuth::allowsProxyStreamProfile()`.
fn allows_profile(auth: &PlaylistAuth, id: i64) -> bool {
    if !auth.proxy_enabled.unwrap_or(false) {
        return false;
    }
    match auth.proxy_profile_access.as_deref() {
        Some("none") => false,
        Some("selected") => crate::playlist::output::items(auth.proxy_stream_profile_ids.as_ref())
            .iter()
            .any(|allowed| php::int(allowed) == id),
        _ => true,
    }
}

/// `Channel::needsProxy()`.
fn needs_proxy(
    channel: &StreamChannel,
    playlist: &Playlist,
    input: &crate::http::input::Input,
    source: Option<&Pool>,
) -> bool {
    let can_use = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
    can_use
        && (channel.row.enable_proxy
            || playlist.enable_proxy
            || input.str("proxy") == Some("true")
            || source.is_some_and(Pool::pools_profiles_through_proxy))
}

/// The proxy controller call for a stream the routes hand to it.
fn proxy_call(
    id: i64,
    playlist: &Playlist,
    username: &str,
    auth: Option<&PlaylistAuth>,
    request: &mut StreamRequest,
) -> ProxyCall {
    // `$request->merge(['username' => ..., 'playlist_auth_id' => ...])`
    request.input.merge("username", Value::String(username.to_owned()));
    if let Some(auth) = auth {
        request.input.merge("playlist_auth_id", Value::from(auth.id));
    }
    ProxyCall {
        id,
        uuid: Some(playlist.uuid.clone()),
        username: Some(username.to_owned()),
        playlist_auth_id: auth.map(|auth| auth.id).filter(|id| *id != 0),
        client_profile: client_profile(&request.input, auth),
    }
}

/// `resolveCatchupChannel()`: the linked catchup channel, else the channel when it has
/// catchup, else its first failover that does.
async fn catchup_channel(channel: &StreamChannel) -> laravel::Result<StreamChannel> {
    if let Some(linked_id) = channel.catchup_channel_id.filter(|id| *id != channel.id())
        && !channel.is_vod()
        && let Some(linked) = StreamChannel::find(linked_id, false).await?
        && linked.row.user_id == channel.row.user_id
        && !linked.is_vod()
        && linked
            .row
            .catchup
            .as_deref()
            .is_some_and(|catchup| php::truthy(&Value::String(catchup.to_owned())))
    {
        return Ok(linked);
    }
    let catchup = channel.row.catchup.clone().unwrap_or_default();
    // `$channel->catchup && $channel->catchup != 0`
    if php::truthy(&Value::String(catchup.clone())) && !php::loose_eq(&Value::String(catchup), &Value::from(0)) {
        return Ok(channel.clone());
    }
    for failover in StreamChannel::failovers(channel.id()).await? {
        if let Some(catchup) = failover.row.catchup.as_deref()
            && catchup != "0"
            && !catchup.is_empty()
        {
            return Ok(failover);
        }
    }
    Ok(channel.clone())
}

/// `resolveProfileRedirectUrl()`: the assigned account's URL, a 503 when every account is
/// busy, or `None` when the item's playlist doesn't use Redirect mode.
async fn profile_redirect_url(
    stream: &StreamRequest,
    username: &str,
    playlist: &Streaming,
    item: RedirectItem<'_>,
) -> laravel::Result<Option<Result<String, Response>>> {
    let item_source = match &item {
        RedirectItem::Channel(channel) => Pool::find_some(channel.row.playlist_id).await?,
        RedirectItem::Episode(episode) => Pool::find_some(Some(episode.row.playlist_id)).await?,
    };
    // `resolveRedirectPlaylist()`
    let pool = match playlist.own_pool() {
        Some(own) => own.uses_profile_redirect().then(|| own.clone()),
        None => item_source.filter(Pool::uses_profile_redirect),
    };
    let Some(pool) = pool else {
        return Ok(None);
    };
    let client = profiles::client_identifier(stream.ip.as_deref(), Some(username));
    let busy = || {
        Err(php_json(
            503,
            &json!({ "error": "All provider profiles have reached their maximum stream limit. Please try again later." }),
        ))
    };
    let Some(profile) = profiles::assign_profile(&pool, client.as_deref()).await? else {
        return Ok(Some(busy()));
    };
    let mut url = match &item {
        RedirectItem::Channel(channel) => {
            source::profile_channel_url(channel, &profile, &pool, &stream.root_url).await?
        }
        RedirectItem::Episode(episode) => {
            source::profile_episode_url(episode, &profile, &pool, &stream.root_url).await?
        }
    };
    if let Some(alias) = &playlist.playlist.alias
        && !url.is_empty()
    {
        let item_playlist = match &item {
            RedirectItem::Channel(channel) => channel.effective_playlist().await?,
            RedirectItem::Episode(episode) => episode.playlist().await?,
        };
        let config = item_playlist.and_then(|item| item.playlist.xtream_config);
        url = alias.replace_provider_url(&url, config.as_ref());
    }
    if url.is_empty() {
        return Ok(Some(busy()));
    }
    Ok(Some(Ok(url)))
}

enum RedirectItem<'a> {
    Channel(&'a StreamChannel),
    Episode(&'a StreamEpisode),
}

/// `applyMediaFlowProxy()`.
fn media_flow(url: &str, stream: &StreamRequest) -> String {
    let environment = Environment::new(stream.root_url.clone(), stream.settings.clone());
    if environment.media_flow_rewrite() {
        environment.media_flow_url(url)
    } else {
        url.to_owned()
    }
}

/// `generateTimeshiftUrl()` for a direct catchup redirect.
async fn timeshift_url(
    stream: &StreamRequest,
    url: &str,
    playlist: &Streaming,
    channel: &StreamChannel,
) -> laravel::Result<String> {
    let source = Pool::find_some(channel.row.playlist_id).await?;
    let pool = source.as_ref().or(playlist.pool.as_ref());
    let timezone = pool
        .and_then(|pool| {
            pool.server_timezone.clone().or_else(|| {
                pool.xtream_status
                    .as_ref()
                    .and_then(|status| status.pointer("/server_info/timezone"))
                    .filter(|zone| !zone.is_null())
                    .map(php::to_string)
            })
        })
        .unwrap_or_else(|| "Etc/UTC".into());
    let catchup = CatchupChannel {
        catchup: channel.row.catchup.clone(),
        catchup_source: channel.row.catchup_source.clone(),
    };
    timeshift::timeshift_url(&stream.input, url, &timezone, &stream.timezone, Some(&catchup))
        .ok_or_else(|| laravel::Error::msg("Could not parse the timeshift date"))
}

/// `resolveCacheHit()`: a redirect to the cached copy when one can play.
async fn cache_hit(
    stream: &StreamRequest,
    item: cached::Item<'_>,
    playlist: &Playlist,
    username: &str,
    password: &str,
    format: &str,
) -> laravel::Result<Option<Response>> {
    if !cached::is_enabled(&stream.settings) || playlist.kind != Kind::Standard {
        return Ok(None);
    }
    let prefers = match &item {
        cached::Item::Channel(channel) => Pool::find_some(channel.row.playlist_id).await?,
        cached::Item::Episode(episode) => Pool::find_some(Some(episode.row.playlist_id)).await?,
    }
    .is_some_and(|pool| pool.prefer_media_server_sources);
    let swapped = if prefers {
        match &item {
            cached::Item::Channel(channel) => media_source::resolve_channel(channel).await?.is_some(),
            cached::Item::Episode(episode) => media_source::resolve_episode(episode).await?.is_some(),
        }
    } else {
        false
    };
    let Some(found) = cached::find_playable(item).await? else {
        return Ok(None);
    };
    if swapped {
        return Ok(None);
    }
    found.mark_played(&stream.timezone).await?;
    let url = format!(
        "{}/cached-content/{}/{}/{}.{}",
        stream.root_url,
        crate::support::url::rawurlencode(username),
        crate::support::url::rawurlencode(password),
        crate::support::url::rawurlencode(&found.uuid),
        crate::support::url::rawurlencode(format)
    );
    Ok(Some(redirect(&url, None)))
}

async fn entry(
    request: Request,
    (username, password, segment): (String, String, String),
    kind: Kind_,
) -> laravel::Result<Response> {
    let Some((stream_id, format)) = split_stream(&segment) else {
        return Ok(editor(&request));
    };
    match kind {
        Kind_::Live => live(&request, &username, &password, &stream_id).await,
        Kind_::Vod => vod(&request, &username, &password, &stream_id, format).await,
        Kind_::Series => series(&request, &username, &password, &stream_id, format).await,
        Kind_::Direct => direct(&request, &username, &password, &stream_id, format).await,
    }
}

/// `handleDirect()`: the stream's kind from its id.
async fn direct(
    request: &Request,
    username: &str,
    password: &str,
    stream_id: &str,
    format: Option<String>,
) -> laravel::Result<Response> {
    if !is_numeric(stream_id) {
        return Ok(error(400, "Invalid stream ID"));
    }
    let id = numeric_id(stream_id).unwrap_or(0);
    if let Some(channel) = StreamChannel::find(id, false).await? {
        return if channel.is_vod() {
            vod(request, username, password, stream_id, format).await
        } else {
            live(request, username, password, stream_id).await
        };
    }
    if StreamEpisode::find(id).await?.is_some() {
        return series(request, username, password, stream_id, format).await;
    }
    Ok(error(404, "Stream not found"))
}

/// `handleLive()`.
async fn live(request: &Request, username: &str, password: &str, stream_id: &str) -> laravel::Result<Response> {
    if !is_numeric(stream_id) {
        return Ok(error(400, "Invalid stream ID"));
    }
    let mut stream = stream_request(request).await?;
    let now = app_time::now(&stream.timezone);
    let Some((playlist, auth)) = authenticate(username, password, now).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    let channel = playlist_channel(&playlist, stream_id).await?;

    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        let Some(network_id) = channel.as_ref().and_then(|channel| channel.row.network_id) else {
            return Ok(error(404, "Network not found or not enabled"));
        };
        return network_stream(&stream, &playlist, network_id).await;
    }
    let Some(channel) = channel else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };

    let is_timeshift = timeshift::is_timeshift_request(&stream.input);
    let stream_channel = if is_timeshift {
        stream.requested_channel_id = Some(channel.id());
        catchup_channel(&channel).await?
    } else {
        channel.clone()
    };
    let source = Pool::find_some(channel.row.playlist_id).await?;
    if needs_proxy(&channel, &playlist, &stream.input, source.as_ref()) {
        let call = proxy_call(stream_channel.id(), &playlist, username, auth.as_ref(), &mut stream);
        let player = stream.input.str("player") == Some("true");
        return Ok(respond(request, controller::channel(stream, call, player).await));
    }

    let streaming = Streaming::load(playlist).await?;
    let url = match profile_redirect_url(&stream, username, &streaming, RedirectItem::Channel(&stream_channel)).await? {
        Some(Ok(url)) => url,
        Some(Err(response)) => return Ok(response),
        None => source::channel_url(&stream_channel, &streaming.playlist).await?,
    };
    if is_timeshift {
        let url = timeshift_url(&stream, &url, &streaming, &stream_channel).await?;
        return Ok(redirect(
            &media_flow(&url, &stream),
            Some(TIMESHIFT_DIRECT_REDIRECT_MAX_AGE),
        ));
    }
    Ok(redirect(&media_flow(&url, &stream), None))
}

/// `handleVod()`.
async fn vod(
    request: &Request,
    username: &str,
    password: &str,
    stream_id: &str,
    format: Option<String>,
) -> laravel::Result<Response> {
    if stream_id.starts_with("aio-") {
        return aiostreams_playback(request, username, password, stream_id).await;
    }
    if !is_numeric(stream_id) {
        return Ok(error(400, "Invalid stream ID"));
    }
    let format = format.unwrap_or_else(|| "ts".into());
    let mut stream = stream_request(request).await?;
    let now = app_time::now(&stream.timezone);
    let Some((playlist, auth)) = authenticate(username, password, now).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    let Some(channel) = playlist_channel(&playlist, stream_id).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    if let Some(response) = cache_hit(
        &stream,
        cached::Item::Channel(&channel),
        &playlist,
        username,
        password,
        &format,
    )
    .await?
    {
        return Ok(response);
    }
    let source = Pool::find_some(channel.row.playlist_id).await?;
    if needs_proxy(&channel, &playlist, &stream.input, source.as_ref()) {
        let call = proxy_call(
            numeric_id(stream_id).unwrap_or(0),
            &playlist,
            username,
            auth.as_ref(),
            &mut stream,
        );
        let player = stream.input.str("player") == Some("true");
        return Ok(respond(request, controller::channel(stream, call, player).await));
    }

    let (channel, streaming) = match media_source::resolve_channel(&channel).await? {
        Some(media) => match media.effective_playlist().await? {
            Some(media_playlist) => (media, media_playlist),
            None => return Ok(editor(request)),
        },
        None => (channel, Streaming::load(playlist).await?),
    };
    let url = match profile_redirect_url(&stream, username, &streaming, RedirectItem::Channel(&channel)).await? {
        Some(Ok(url)) => url,
        Some(Err(response)) => return Ok(response),
        None => source::channel_url(&channel, &streaming.playlist).await?,
    };
    Ok(redirect(&media_flow(&url, &stream), None))
}

/// `handleSeries()`.
async fn series(
    request: &Request,
    username: &str,
    password: &str,
    stream_id: &str,
    format: Option<String>,
) -> laravel::Result<Response> {
    if stream_id.starts_with("aio-") {
        return aiostreams_playback(request, username, password, stream_id).await;
    }
    if !is_numeric(stream_id) {
        return Ok(error(400, "Invalid stream ID"));
    }
    let format = format.unwrap_or_else(|| "mp4".into());
    let mut stream = stream_request(request).await?;
    let now = app_time::now(&stream.timezone);
    let Some((playlist, auth)) = authenticate(username, password, now).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    let Some(episode) = playlist_episode(&playlist, stream_id).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    if playlist.kind == Kind::Standard {
        failover_repair::prefetch(&episode, &stream.settings).await?;
    }
    if let Some(response) = cache_hit(
        &stream,
        cached::Item::Episode(&episode),
        &playlist,
        username,
        password,
        &format,
    )
    .await?
    {
        return Ok(response);
    }
    let can_use = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
    if (playlist.enable_proxy || stream.input.str("proxy") == Some("true")) && can_use {
        let call = proxy_call(
            numeric_id(stream_id).unwrap_or(0),
            &playlist,
            username,
            auth.as_ref(),
            &mut stream,
        );
        let player = stream.input.str("player") == Some("true");
        return Ok(respond(request, controller::episode(stream, call, player).await));
    }

    let (episode, streaming) = match media_source::resolve_episode(&episode).await? {
        Some(media) => match media.playlist().await? {
            Some(media_playlist) => (media, media_playlist),
            None => return Ok(editor(request)),
        },
        None => (episode, Streaming::load(playlist).await?),
    };
    let url = match profile_redirect_url(&stream, username, &streaming, RedirectItem::Episode(&episode)).await? {
        Some(Ok(url)) => url,
        Some(Err(response)) => return Ok(response),
        None => source::episode_url(&episode, &streaming.playlist).await?,
    };
    Ok(redirect(&media_flow(&url, &stream), None))
}

/// `handleTimeshift()`.
async fn timeshift_entry(
    request: Request,
    username: String,
    password: String,
    duration: String,
    date: String,
    segment: String,
) -> laravel::Result<Response> {
    let Some((stream_id, _format)) = split_stream(&segment) else {
        return Ok(editor(&request));
    };
    // `int $duration`: anything else is a TypeError the editor renders
    let Some(duration) = numbers::numeric(&duration).filter(|value| value.fract() == 0.0) else {
        return Ok(editor(&request));
    };
    if !is_numeric(&stream_id) {
        return Ok(error(400, "Invalid stream ID"));
    }
    let mut stream = stream_request(&request).await?;
    let now = app_time::now(&stream.timezone);
    let Some((playlist, auth)) = authenticate(&username, &password, now).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    let Some(channel) = playlist_channel(&playlist, &stream_id).await? else {
        return Ok(error(403, "Unauthorized or stream not found"));
    };
    stream.requested_channel_id = Some(channel.id());
    let timeshift_channel = catchup_channel(&channel).await?;

    // A Unix timestamp is formatted in the app timezone, which the window is read in
    let date = if !date.is_empty() && date.bytes().all(|byte| byte.is_ascii_digit()) {
        laravel::time::Timestamp::from_second(numbers::int(&date))
            .map(|at| {
                at.to_zoned_datetime(stream.timezone.clone())
                    .strftime("%Y-%m-%d:%H-%M-%S")
                    .to_string()
            })
            .unwrap_or(date)
    } else {
        date
    };
    stream.input.merge("timeshift_duration", Value::from(duration as i64));
    stream.input.merge("timeshift_date", Value::String(date));
    stream.input.merge("username", Value::String(username.clone()));
    if let Some(auth) = &auth {
        stream.input.merge("playlist_auth_id", Value::from(auth.id));
    }

    let can_use = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
    if (playlist.enable_proxy || stream.input.str("proxy") == Some("true")) && can_use {
        let call = ProxyCall {
            id: timeshift_channel.id(),
            uuid: Some(playlist.uuid.clone()),
            username: Some(username.clone()),
            playlist_auth_id: auth.as_ref().map(|auth| auth.id),
            client_profile: client_profile(&stream.input, auth.as_ref()),
        };
        return Ok(respond(&request, controller::channel(stream, call, false).await));
    }
    let streaming = Streaming::load(playlist).await?;
    let url = match profile_redirect_url(
        &stream,
        &username,
        &streaming,
        RedirectItem::Channel(&timeshift_channel),
    )
    .await?
    {
        Some(Ok(url)) => url,
        Some(Err(response)) => return Ok(response),
        None => source::channel_url(&timeshift_channel, &streaming.playlist).await?,
    };
    let url = timeshift_url(&stream, &url, &streaming, &timeshift_channel).await?;
    Ok(redirect(
        &media_flow(&url, &stream),
        Some(TIMESHIFT_DIRECT_REDIRECT_MAX_AGE),
    ))
}

/// A network's broadcast columns.
#[derive(db::FromRow)]
struct BroadcastState {
    uuid: Option<laravel::str::Uuid>,
    broadcast_enabled: Option<bool>,
    broadcast_requested: Option<bool>,
    broadcast_started_at: Option<laravel::time::Timestamp>,
    broadcast_pid: Option<i64>,
}

/// `handleNetworkStream()`: an enabled network's HLS (while broadcasting) or TS stream.
async fn network_stream(stream: &StreamRequest, playlist: &Playlist, network_id: i64) -> laravel::Result<Response> {
    let network = db::table("networks")
        .select([
            "uuid",
            "broadcast_enabled",
            "broadcast_requested",
            "broadcast_started_at",
            "broadcast_pid",
        ])
        .filter(col("network_playlist_id").eq(playlist.id) & col("id").eq(network_id) & col("enabled").eq(true))
        .first::<BroadcastState>()
        .await?;
    let Some(network) = network else {
        return Ok(error(404, "Network not found or not enabled"));
    };
    if !network.broadcast_enabled.unwrap_or(false) {
        return Ok(error(503, "Network broadcast not enabled"));
    }
    let uuid = network.uuid.map(|uuid| uuid.to_string()).unwrap_or_default();
    // `isBroadcasting()`: started, with a process
    let broadcasting = network.broadcast_started_at.is_some() && network.broadcast_pid.is_some();
    let requested = network.broadcast_requested.unwrap_or(false);
    let url = if broadcasting || requested {
        format!("{}/network/{uuid}/live.m3u8", stream.root_url)
    } else {
        format!("{}/network/{uuid}/stream.ts", stream.root_url)
    };
    Ok(redirect(&url, None))
}

/// `handleAioStreamsPlayback()`: an `aio-{integration}-{token}` candidate, re-authorized for
/// the credentials on every request.
async fn aiostreams_playback(
    request: &Request,
    username: &str,
    password: &str,
    stream_id: &str,
) -> laravel::Result<Response> {
    static AIO: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^aio-(\d+)-([A-Za-z0-9]{40})$").unwrap());
    let Some(m) = AIO.captures(stream_id) else {
        return Ok(error(400, "Invalid stream ID"));
    };
    let integration_id = numbers::int(&m[1]);
    let settings = GeneralSettings::load().await?;
    let now = app_time::now(&settings.timezone());
    let integration = match crate::xtream::login::credentials(username, password, now).await? {
        Some(login) if login.method != crate::xtream::AuthMethod::PlaylistAuth || login.playlist_auth.is_some() => {
            crate::xtream::aiostreams::authorized_integration(&login, integration_id).await?
        }
        _ => None,
    };
    let Some(integration) = integration else {
        return Ok(error(401, "Unauthorized"));
    };
    super::media_proxy::aiostreams_live_token(request, integration.id, &m[2]).await
}

/// `DispatcharrController::proxyStream()`: a channel by its UUID, streamed for the playlist
/// of a valid Dispatcharr token (else the channel's own playlist), through the proxy when
/// the playlist uses it, else redirected to its URL.
async fn dispatcharr_stream(request: Request, uuid: String) -> laravel::Result<Response> {
    // The route's `where('uuid', ...)`: a lowercase UUID, else no route of the editor's
    let shape = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = uuid.split('-').collect();
    let is_uuid = parts.len() == shape.len()
        && parts.iter().zip(shape).all(|(part, length)| {
            part.len() == length && part.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        });
    if !is_uuid {
        return Ok(editor(&request));
    }
    let channel = db::table("channels")
        .select(["id", "enabled", "playlist_id"])
        .filter(col("uuid").eq(uuid) & col("channels.is_aio_failover_clone").eq(false))
        .first::<(i64, Option<bool>, Option<i64>)>()
        .await?;
    let Some((channel_id, Some(true), own_playlist_id)) = channel else {
        return Ok(error(404, "Channel not found"));
    };

    let mut playlist = None;
    if let Some(bearer) = super::dispatcharr::bearer_token(&request)
        && let Some(payload) = super::dispatcharr::verify_token(&bearer)
        // `($payload['exp'] ?? 0) >= time()`, on the real clock
        && payload.get("exp").map_or(0, php::int) >= laravel::time::Timestamp::now().as_second()
    {
        playlist = super::dispatcharr::payload_playlist(&payload).await?;
    }
    if playlist.is_none()
        && let Some(id) = own_playlist_id
    {
        playlist = output::find(Kind::Standard, id).await?;
    }
    let Some(playlist) = playlist else {
        return Ok(error(404, "Playlist not found"));
    };

    if playlist.enable_proxy {
        let stream = stream_request(&request).await?;
        // `$request->input('username', $request->header('X-Username'))`
        let username = match stream.input.get("username").filter(|value| !value.is_null()) {
            Some(value) => Some(php::to_string(value)),
            None => request.header("x-username").map(str::to_owned),
        };
        let playlist_auth_id = stream
            .input
            .get("playlist_auth_id")
            .filter(|value| php::truthy(value))
            .map(php::int);
        let call = ProxyCall {
            id: channel_id,
            uuid: Some(playlist.uuid.clone()),
            username,
            playlist_auth_id,
            client_profile: None,
        };
        return Ok(respond(&request, controller::channel(stream, call, false).await));
    }
    let Some(channel) = StreamChannel::find(channel_id, false).await? else {
        return Ok(editor(&request));
    };
    let url = source::channel_url(&channel, &playlist).await?;
    Ok(redirect(&url, None))
}
