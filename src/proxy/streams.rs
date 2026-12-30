//! `M3uProxyService::getChannelUrl()` and `getEpisodeUrl()`: the proxy URL a player is sent
//! to for a channel or episode. An existing pooled stream is reused when one serves it;
//! otherwise capacity (the playlists' own limits, the viewer's, the provider profiles') is
//! checked and a new stream is created on the m3u-proxy.

use std::time::Duration;

use laravel::db::{self, col};
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::client;
use super::playlist::{Pool, Streaming};
use super::profiles::{self, PlaylistProfile};
use super::source::{self, StreamChannel, StreamEpisode};
use super::stream_profile::StreamProfile;
use super::timeshift::{self, CatchupChannel};
use crate::http::input::Input;
use crate::models::{PlaylistAuth, User};
use crate::playlist::output::Kind;
use crate::support::json as php;
use crate::support::network_guard;
use crate::support::php_cache;
use crate::support::settings::GeneralSettings;

/// `TIMESHIFT_REDIRECT_MAX_AGE`.
pub const TIMESHIFT_REDIRECT_MAX_AGE: u32 = 10;
/// `TIMESHIFT_SESSION_TTL`.
const TIMESHIFT_SESSION_TTL: i64 = 6 * 60 * 60;

const PROFILES_FULL: &str = "All provider profiles have reached their maximum stream limit. Please try again later.";
const PLAYLISTS_FULL: &str = "All playlists have reached their maximum stream limit. Please try again later.";
const VIEWER_FULL: &str = "You have reached your maximum allowed concurrent streams.";

/// Why no URL came back: `abort(503, ...)`, or an exception (a 500).
#[derive(Debug)]
pub enum Failure {
    Unavailable(&'static str),
    Error(laravel::Error),
}

impl From<laravel::Error> for Failure {
    fn from(error: laravel::Error) -> Self {
        Self::Error(error)
    }
}

pub type Outcome = Result<String, Failure>;

/// What the request contributes: its input (with the stream routes' merged fields), the
/// client, and the attributes the stream routes set.
#[derive(Debug, Clone)]
pub struct StreamRequest {
    pub input: Input,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    /// `url('')`.
    pub root_url: String,
    /// `getSchemeAndHttpHost()`.
    pub scheme_and_host: String,
    /// `ProxyFacade::getBaseUrl()`.
    pub base_url: String,
    pub settings: GeneralSettings,
    pub timezone: TimeZone,
    /// The `requested_channel_id` / `requested_episode_id` attributes.
    pub requested_channel_id: Option<i64>,
    pub requested_episode_id: Option<i64>,
}

/// `M3uProxyService::usingResolver()`.
pub fn using_resolver(settings: &GeneralSettings) -> bool {
    Settings::load(settings).using_resolver
}

/// The proxy settings `M3uProxyService`'s constructor reads.
struct Settings {
    stop_oldest_on_limit: bool,
    auto_resolve: bool,
    resolver_url: Option<String>,
    using_resolver: bool,
}

impl Settings {
    fn load(settings: &GeneralSettings) -> Self {
        let mut using = settings.bool("enable_failover_resolver", false);
        let mut url = settings
            .string("failover_resolver_url")
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_owned();
        if let Some(configured) = crate::config::editor()
            .m3u_proxy_failover_resolver_url
            .filter(|url| !url.is_empty())
        {
            using = true;
            url = configured.trim_end_matches('/').to_owned();
        }
        Self {
            stop_oldest_on_limit: settings.bool("proxy_stop_oldest_on_limit", false),
            auto_resolve: settings.bool("m3u_proxy_public_url_auto_resolve", false),
            using_resolver: using && !url.is_empty(),
            resolver_url: Some(url).filter(|url| !url.is_empty()),
        }
    }

    /// `getFailoverResolverUrl()`.
    fn failover_resolver_url(&self) -> Option<String> {
        self.resolver_url
            .as_ref()
            .map(|url| with_callback_token(&format!("{url}/api/m3u-proxy/failover-resolver")))
    }
}

/// `withCallbackToken()`.
fn with_callback_token(url: &str) -> String {
    match client::api_token() {
        Some(token) => format!(
            "{url}{}api_token={}",
            if url.contains('?') { '&' } else { '?' },
            crate::support::url::rawurlencode(&token)
        ),
        None => url.to_owned(),
    }
}

/// `getPublicUrl()`.
fn public_url(request: &StreamRequest, settings: &Settings) -> String {
    public_url_for(&request.scheme_and_host, &request.base_url, settings.auto_resolve)
}

/// `getPublicUrl()` for a request's scheme and host and `ProxyFacade::getBaseUrl()`.
pub fn proxy_public_url(scheme_and_host: &str, base_url: &str, settings: &GeneralSettings) -> String {
    public_url_for(scheme_and_host, base_url, Settings::load(settings).auto_resolve)
}

fn public_url_for(scheme_and_host: &str, base_url: &str, auto_resolve: bool) -> String {
    if auto_resolve {
        return format!("{}/m3u-proxy", scheme_and_host.trim_end_matches('/'));
    }
    if let Some(public) = crate::config::editor()
        .m3u_proxy_public_url
        .filter(|url| !url.is_empty())
    {
        return format!("{}/m3u-proxy", public.trim_end_matches('/'));
    }
    format!("{base_url}/m3u-proxy")
}

/// `buildProxyUrl()`: the stream's URL for its format, with the viewer's username.
fn proxy_url(
    request: &StreamRequest,
    settings: &Settings,
    stream_id: &str,
    format: &str,
    username: Option<&str>,
) -> String {
    let url = stream_url(&public_url(request, settings), stream_id, format);
    match username.filter(|username| !username.is_empty()) {
        Some(username) => format!(
            "{url}{}username={}",
            if crate::support::php_url::query(&url).is_some_and(|query| !query.is_empty()) {
                '&'
            } else {
                '?'
            },
            crate::support::url::urlencode(username)
        ),
        None => url,
    }
}

/// `buildStreamUrl()`.
fn stream_url(base: &str, stream_id: &str, format: &str) -> String {
    match format {
        "hls" | "m3u8" => format!("{base}/hls/{stream_id}/playlist.m3u8"),
        "mpd" | "dash" => format!("{base}/dash/{stream_id}/manifest.mpd"),
        _ => format!("{base}/stream/{stream_id}"),
    }
}

/// `getDvrCallbackUrl()`: the DVR callback on the failover resolver when one is set (even
/// when it isn't in use), else on the editor's proxy base URL, with the proxy's token.
pub fn dvr_callback_url(settings: &GeneralSettings, base_url: &str) -> String {
    let url = Settings::load(settings)
        .resolver_url
        .unwrap_or_else(|| base_url.to_owned());
    with_callback_token(&format!("{url}/api/dvr/callback"))
}

/// `getWebhookUrl()`: the proxy's event webhook on the failover resolver, with the proxy's
/// token, or `None` when no resolver URL is set (webhooks are optional).
pub fn webhook_url(settings: &GeneralSettings) -> Option<String> {
    Settings::load(settings)
        .resolver_url
        .map(|url| with_callback_token(&format!("{url}/api/m3u-proxy/webhooks")))
}

/// `getBroadcastCallbackUrl()`: the network broadcast callback on the failover resolver when
/// one is set, else on `ProxyFacade::getBaseUrl()`, with the proxy's token.
pub fn broadcast_callback_url(settings: &GeneralSettings, base_url: &str) -> String {
    let url = Settings::load(settings)
        .resolver_url
        .unwrap_or_else(|| base_url.to_owned());
    with_callback_token(&format!("{url}/api/m3u-proxy/broadcast/callback"))
}

/// `getActiveStreamUrlForChannel()`: the internal URL of a live stream the proxy already has
/// open for the channel (through any playlist), for a DVR recording to read from instead of
/// opening its own provider connection. Catchup streams don't count, untranscoded ones win,
/// and DASH (which has no capture path) is passed over.
pub async fn active_stream_url_for_channel(channel_id: i64) -> Option<String> {
    let streams = client::streams_by_metadata("original_channel_id", &channel_id.to_string()).await?;
    let mut streams: Vec<Value> = streams
        .into_iter()
        .filter(|stream| {
            let meta = &stream["metadata"];
            php::loose_eq(&meta["original_channel_id"], &json!(channel_id))
                && meta.get("timeshift").and_then(Value::as_str) != Some("true")
        })
        .collect();
    // `sortBy()` is stable, so equal streams keep the proxy's order
    streams.sort_by_key(|stream| stream["metadata"].get("transcoding").and_then(Value::as_str) == Some("true"));
    let base = client::api_base_url()?;
    for stream in &streams {
        let format = active_stream_format(stream).await;
        if format != "mpd" && format != "dash" {
            let id = stream.get("stream_id").map(php::to_string).unwrap_or_default();
            return Some(stream_url(&base, &id, &format));
        }
    }
    None
}

/// `getActiveStreamFormat()`: the format a listed stream's viewers were given.
async fn active_stream_format(stream: &Value) -> String {
    let meta = &stream["metadata"];
    let flag = |name: &str| meta.get(name).and_then(Value::as_str) == Some("true");
    if flag("transcoding") {
        let id = meta.get("profile_id").filter(|id| php::is_numeric(id)).map(php::int);
        return StreamProfile::find_some(id)
            .await
            .ok()
            .flatten()
            .and_then(|profile| profile.format)
            .unwrap_or_else(|| "ts".into());
    }
    // Normalized streams are always served as MPEG-TS
    if flag("normalize_live_output") {
        return "ts".into();
    }
    if stream.get("stream_type").and_then(Value::as_str) == Some("HLS") {
        return "hls".into();
    }
    format_from_url(stream.get("url").and_then(Value::as_str))
}

/// `getFormatFromUrl()`: the path's extension, `m3u8` as `hls`.
pub fn format_from_url(url: Option<&str>) -> String {
    let url = url.unwrap_or("");
    let path = crate::support::php_url::path(url).unwrap_or(url);
    let extension = crate::support::php_url::extension(path);
    if extension == "m3u8" {
        "hls".into()
    } else {
        extension.to_owned()
    }
}

/// `isNormalizableLiveChannel()`.
fn is_normalizable(channel: &StreamChannel, url: Option<&str>) -> bool {
    channel.is_vod == Some(false) && matches!(format_from_url(url).to_lowercase().as_str(), "" | "ts" | "mpegts")
}

/// `normalizationEncoder()`.
fn normalization_encoder(settings: &GeneralSettings) -> String {
    match settings.string("proxy_normalization_encoder").as_deref() {
        Some(encoder @ ("cpu" | "vaapi" | "qsv")) => encoder.to_owned(),
        _ => "cpu".into(),
    }
}

/// `findExistingPooledStream()`.
#[allow(clippy::too_many_arguments)]
async fn find_pooled(
    settings: &GeneralSettings,
    model_id: i64,
    playlist_uuid: &str,
    profile_id: Option<i64>,
    provider_profile_id: Option<i64>,
    kind: &str,
    normalize: bool,
) -> Option<String> {
    let field = format!("original_{kind}_id");
    let streams = client::streams_by_metadata(&field, &model_id.to_string()).await?;
    for stream in streams {
        let metadata = stream.get("metadata").cloned().unwrap_or(Value::Null);
        let meta = |key: &str| metadata.get(key).filter(|value| !value.is_null());
        if meta("timeshift").and_then(Value::as_str) == Some("true") {
            continue;
        }
        let transcoded = meta("transcoding").and_then(Value::as_str) == Some("true");
        if kind == "channel" && profile_id.is_none() {
            let mut expected = false;
            if normalize {
                let source_url = stream.get("url").and_then(Value::as_str).filter(|url| !url.is_empty());
                let (Some(source_url), true, true, true) = (
                    source_url,
                    meta("type").and_then(Value::as_str) == Some("channel"),
                    meta("id").is_some_and(php::truthy),
                    meta("playlist_uuid").is_some_and(php::truthy),
                ) else {
                    continue;
                };
                let id = meta("id").map_or(0, php::int);
                let Ok(Some(source_channel)) = StreamChannel::find(id, true).await else {
                    continue;
                };
                if source_channel.is_vod.is_none() {
                    continue;
                }
                expected = is_normalizable(&source_channel, Some(source_url));
            }
            if (meta("normalize_live_output").and_then(Value::as_str) == Some("true")) != expected {
                continue;
            }
            if expected
                && meta("normalization_encoder").map_or("cpu".to_owned(), php::to_string)
                    != normalization_encoder(settings)
            {
                continue;
            }
        }
        let transcoding_match = match profile_id {
            Some(profile_id) => {
                transcoded && meta("profile_id").is_some_and(|id| php::loose_eq(id, &Value::from(profile_id)))
            }
            None => !transcoded,
        };
        if meta(&field).is_some_and(|id| php::loose_eq(id, &Value::from(model_id)))
            && meta("original_playlist_uuid").and_then(Value::as_str) == Some(playlist_uuid)
            && transcoding_match
            && provider_profile_id.is_none_or(|provider| {
                meta("provider_profile_id").is_some_and(|id| php::loose_eq(id, &Value::from(provider)))
            })
        {
            return stream.get("stream_id").map(php::to_string);
        }
    }
    None
}

/// `timeshiftSessionKey()`.
fn timeshift_session_key(
    request: &StreamRequest,
    channel_id: i64,
    playlist_uuid: &str,
    profile: Option<&StreamProfile>,
    username: Option<&str>,
) -> String {
    let input = |key: &str| {
        request
            .input
            .get(key)
            .filter(|value| !value.is_null())
            .map(php::to_string)
    };
    let parts = [
        request.ip.clone().unwrap_or_default(),
        input("client_id")
            .or_else(|| request.user_agent.clone())
            .unwrap_or_default(),
        username.unwrap_or("").to_owned(),
        playlist_uuid.to_owned(),
        channel_id.to_string(),
        profile.map(|profile| profile.id.to_string()).unwrap_or_default(),
        input("timeshift_duration").unwrap_or_default(),
        input("timeshift_date").unwrap_or_default(),
        input("utc").unwrap_or_default(),
        input("lutc").unwrap_or_default(),
    ];
    format!("timeshift_session:{}", crate::support::hash::sha1(&parts.join("|")))
}

/// `rememberTimeshiftSession()`.
async fn remember_timeshift(key: Option<&str>, stream_id: &str, url: String) -> String {
    if let Some(key) = key {
        php_cache::put(
            key,
            &json!({ "stream_id": stream_id, "url": url }),
            TIMESHIFT_SESSION_TTL,
        )
        .await;
    }
    url
}

/// `URL::signedRoute('dvr.recording.hls.signed', ['uuid' => ...], absolute: false)` behind
/// `url()`.
fn dvr_signed_url(root_url: &str, uuid: &str) -> String {
    let path = format!("/dvr/signed/{}/live.m3u8", crate::support::url::rawurlencode(uuid));
    format!("{root_url}{}", crate::support::url::signed_relative(&path))
}

/// `resolveChannelHeaderOverrides()`: a channel's `#EXTVLCOPT` / `#KODIPROP` user agent and
/// headers.
fn channel_header_overrides(channel: &StreamChannel) -> (Option<String>, Vec<(String, Value)>) {
    let mut user_agent = None;
    let mut headers: Vec<(String, Value)> = Vec::new();
    let set = |headers: &mut Vec<(String, Value)>, name: &str, value: Value| match headers
        .iter_mut()
        .find(|(existing, _)| existing == name)
    {
        Some(entry) => entry.1 = value,
        None => headers.push((name.to_owned(), value)),
    };
    for option in php_items(channel.row.extvlcopt.as_ref()) {
        let key = option.get("key").map(php::to_string).unwrap_or_default().to_lowercase();
        let Some(value) = option
            .get("value")
            .filter(|value| !value.is_null() && !php::to_string(value).is_empty())
        else {
            continue;
        };
        match key.as_str() {
            "http-user-agent" => user_agent = Some(php::to_string(value)),
            "http-referrer" | "http-referer" => set(&mut headers, "Referer", value.clone()),
            "http-origin" => set(&mut headers, "Origin", value.clone()),
            "http-cookie" => set(&mut headers, "Cookie", value.clone()),
            _ => {}
        }
    }
    for property in php_items(channel.row.kodidrop.as_ref()) {
        let key = property
            .get("key")
            .map(php::to_string)
            .unwrap_or_default()
            .to_lowercase();
        let value = property
            .get("value")
            .filter(|value| !value.is_null())
            .map(php::to_string);
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            continue;
        };
        if key != "inputstream.adaptive.stream_headers" {
            continue;
        }
        for (name, header_value) in crate::http::input::parse_str(&value.replace("&amp;", "&")) {
            if name.to_lowercase() == "user-agent" {
                user_agent = Some(php::to_string(&header_value));
            } else {
                set(&mut headers, &name, header_value);
            }
        }
    }
    (user_agent, headers)
}

fn php_items(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `$playlist->custom_headers ?? []` merged with more `['header' => ..., 'value' => ...]`.
fn header_list(custom: Option<&Value>) -> Vec<Value> {
    php_items(custom)
}

/// `createStream()` / `createTranscodedStream()`'s shared payload fields.
fn finish_payload(
    payload: &mut Map<String, Value>,
    metadata: &Map<String, Value>,
    failovers: &Failovers,
    user_agent: Option<&str>,
    headers: &[Value],
    settings: &GeneralSettings,
    proxy: &Settings,
) {
    if metadata.get("strict_live_ts").is_some_and(php::truthy) {
        payload.insert("strict_live_ts".into(), Value::Bool(true));
    }
    if metadata.get("use_sticky_session").is_some_and(php::truthy) {
        payload.insert("use_sticky_session".into(), Value::Bool(true));
    }
    apply_global_stream_settings(payload, settings);
    match failovers {
        Failovers::Urls(urls) if !urls.is_empty() => {
            payload.insert("failover_urls".into(), json!(urls));
        }
        Failovers::Resolver(true) => {
            payload.insert(
                "failover_resolver_url".into(),
                proxy.failover_resolver_url().map_or(Value::Null, Value::String),
            );
        }
        _ => {}
    }
    if let Some(user_agent) = user_agent.filter(|agent| php::truthy(&Value::String((*agent).to_owned()))) {
        payload.insert("user_agent".into(), Value::String(user_agent.to_owned()));
    }
    let mut normalized = Map::new();
    for header in headers {
        if let Some(name) = header.get("header").filter(|name| !name.is_null()) {
            normalized.insert(
                php::to_string(name),
                header.get("value").cloned().unwrap_or(Value::Null),
            );
        }
    }
    if !normalized.is_empty() {
        payload.insert("headers".into(), Value::Object(normalized));
    }
}

/// Holds a stream to the addresses its owner may reach: refused when its URL isn't one, without
/// the failovers that aren't, and with the limit passed on for the redirects the proxy follows.
async fn hold_to_owner(
    payload: &mut Map<String, Value>,
    url: &str,
    failovers: &Failovers,
    owner: Option<i64>,
) -> laravel::Result<Failovers> {
    let origins = network_guard::stream_origins(owner).await;
    let origins = origins.as_deref();
    network_guard::check_stream_source(url, origins)
        .await
        .map_err(laravel::Error::msg)?;
    if let Some(origins) = origins {
        payload.insert("private_origins".into(), json!(origins));
    }
    Ok(match failovers {
        Failovers::Resolver(any) => Failovers::Resolver(*any),
        Failovers::Urls(urls) => {
            let mut allowed = Vec::with_capacity(urls.len());
            for url in urls {
                if network_guard::check_stream_source(url, origins).await.is_ok() {
                    allowed.push(url.clone());
                }
            }
            Failovers::Urls(allowed)
        }
    })
}

/// `applyGlobalStreamSettings()`.
fn apply_global_stream_settings(payload: &mut Map<String, Value>, settings: &GeneralSettings) {
    let float = |name: &str, default: f64| {
        let value = settings
            .value(name)
            .filter(|value| !value.is_null())
            .map_or(default, php::float);
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    };
    if settings.bool("enable_silence_detection", false) {
        payload.insert("enable_silence_detection".into(), Value::Bool(true));
        payload.insert("silence_threshold_db".into(), float("silence_threshold_db", -50.0));
        payload.insert("silence_duration".into(), float("silence_duration", 3.0));
        payload.insert("silence_check_interval".into(), float("silence_check_interval", 10.0));
        payload.insert(
            "silence_failover_threshold".into(),
            Value::from(
                settings
                    .value("silence_failover_threshold")
                    .filter(|value| !value.is_null())
                    .map_or(3, php::int),
            ),
        );
        payload.insert(
            "silence_monitoring_grace_period".into(),
            float("silence_monitoring_grace_period", 15.0),
        );
    }
    let window = if settings.bool("silent_close_retry_enabled", false) {
        settings
            .value("silent_close_retry_window")
            .filter(|value| !value.is_null())
            .map_or(60, php::int)
            .max(0)
    } else {
        0
    };
    payload.insert("silent_close_retry_window".into(), Value::from(window));
}

/// A stream's failovers: their URLs, or (with the failover resolver) whether there are any.
enum Failovers {
    Urls(Vec<String>),
    Resolver(bool),
}

/// `createStream()`.
#[allow(clippy::too_many_arguments)]
async fn create_stream(
    url: &str,
    failovers: &Failovers,
    user_agent: Option<&str>,
    headers: &[Value],
    metadata: Map<String, Value>,
    normalize: bool,
    settings: &GeneralSettings,
    proxy: &Settings,
    owner: Option<i64>,
) -> laravel::Result<String> {
    let mut payload = Map::new();
    payload.insert("url".into(), Value::String(url.to_owned()));
    payload.insert("metadata".into(), Value::Object(metadata.clone()));
    if normalize {
        payload.insert("normalize_live_output".into(), Value::Bool(true));
        payload.insert(
            "normalization_encoder".into(),
            Value::String(normalization_encoder(settings)),
        );
    }
    let failovers = hold_to_owner(&mut payload, url, failovers, owner).await?;
    finish_payload(
        &mut payload,
        &metadata,
        &failovers,
        user_agent,
        headers,
        settings,
        proxy,
    );
    client::create("/streams", &Value::Object(payload))
        .await
        .inspect_err(|_| {
            tracing::error!("Error creating/updating stream on m3u-proxy");
        })
}

/// `createDirectStreamUrl()`: the URL registered with the proxy as a plain stream (no
/// failovers), served `raw` from the proxy's public address.
pub async fn direct_stream_url(
    request: &StreamRequest,
    url: &str,
    headers: &[Value],
    metadata: Map<String, Value>,
    owner: Option<i64>,
) -> laravel::Result<String> {
    let proxy = Settings::load(&request.settings);
    let stream_id = create_stream(
        url,
        &Failovers::Urls(Vec::new()),
        None,
        headers,
        metadata,
        false,
        &request.settings,
        &proxy,
        owner,
    )
    .await?;
    Ok(proxy_url(request, &proxy, &stream_id, "raw", None))
}

/// `createTranscodedStream()`.
#[allow(clippy::too_many_arguments)]
async fn create_transcoded_stream(
    url: &str,
    profile: &StreamProfile,
    failovers: &Failovers,
    user_agent: Option<&str>,
    headers: &[Value],
    metadata: Map<String, Value>,
    settings: &GeneralSettings,
    proxy: &Settings,
    owner: Option<i64>,
) -> laravel::Result<String> {
    let mut payload = Map::new();
    payload.insert("url".into(), Value::String(url.to_owned()));
    if profile.is_resolver() {
        payload.insert("resolver".into(), json!(profile.backend));
        payload.insert(
            "resolver_args".into(),
            Value::String(profile.args.clone().unwrap_or_default()),
        );
        payload.insert(
            "cookies_path".into(),
            profile
                .cookies_path
                .clone()
                .filter(|path| php::truthy(&Value::String(path.clone())))
                .map_or(Value::Null, Value::String),
        );
    } else {
        payload.insert("profile".into(), json!(profile.args));
        // Only an admin's FFmpeg arguments may name files on the proxy's host
        payload.insert(
            "restrict_profile".into(),
            json!(!User::reads_local_paths(profile.user_id).await?),
        );
    }
    payload.insert("metadata".into(), Value::Object(metadata.clone()));
    let failovers = hold_to_owner(&mut payload, url, failovers, owner).await?;
    finish_payload(
        &mut payload,
        &metadata,
        &failovers,
        user_agent,
        headers,
        settings,
        proxy,
    );
    client::create("/transcode", &Value::Object(payload))
        .await
        .inspect_err(|_| {
            tracing::error!(profile_id = profile.id, "Error creating transcoded stream on m3u-proxy");
        })
}

/// `enforceResolverConnectionLimit()`: evicts the oldest streams on a resolver profile at
/// its limit.
async fn enforce_resolver_limit(profile: &StreamProfile) {
    let Some(max) = profile.max_connections.filter(|_| profile.is_resolver()).map(i64::from) else {
        return;
    };
    let id = profile.id.to_string();
    let mut active = client::count_by_metadata("profile_id", &id).await;
    while active >= max {
        // The proxy has dropped the stream by the time it answers, so the count already
        // reflects it (#1904)
        if client::stop_oldest_by_metadata("profile_id", &id, None).await == 0 {
            break;
        }
        active = client::count_by_metadata("profile_id", &id).await;
    }
}

/// `checkAndEnforceAuthStreamLimit()`: whether the viewer may open another stream.
async fn viewer_within_limit(playlist_auth_id: i64, exclude: i64, proxy: &Settings) -> laravel::Result<bool> {
    let Some(auth) = PlaylistAuth::query().find(playlist_auth_id).await? else {
        return Ok(true);
    };
    let Some(max) = auth.max_connections.filter(|max| *max != 0).map(i64::from) else {
        return Ok(true);
    };
    let id = playlist_auth_id.to_string();
    let mut active = client::count_by_metadata("playlist_auth_id", &id).await;
    if active < max {
        return Ok(true);
    }
    if (auth.stop_oldest_on_limit.unwrap_or(false) || proxy.stop_oldest_on_limit)
        && client::stop_oldest_by_metadata("playlist_auth_id", &id, Some(exclude)).await > 0
    {
        active = client::count_by_metadata("playlist_auth_id", &id).await;
    }
    Ok(active < max)
}

/// The channel ids a playlist's DVR is recording now.
async fn recording_channel_ids(playlist: &Streaming) -> laravel::Result<Vec<i64>> {
    let Some(setting) = playlist.dvr_setting_id().await? else {
        return Ok(Vec::new());
    };
    let channel_ids = db::table("dvr_recordings")
        .filter(col("dvr_setting_id").eq(setting) & col("status").eq("recording"))
        .pluck::<Option<i64>>("channel_id")
        .await?;
    Ok(channel_ids.into_iter().map(|id| id.unwrap_or(0)).collect())
}

/// Evicts the oldest live viewer stream of `kind` on the playlist (never `exclude` or a
/// recording's channel); whether one was stopped.
async fn evict_oldest_live(playlist_uuid: &str, kind: &str, exclude: i64, protected: &[i64]) -> bool {
    let id_field = format!("{kind}_id");
    let mut candidates: Vec<client::LiveStream> = client::active_live_streams()
        .await
        .into_iter()
        .filter(|stream| {
            let meta = |key: &str| stream.metadata.get(key).filter(|value| !value.is_null());
            let id = meta(&id_field).or_else(|| meta("id")).map_or(0, php::int);
            meta("type").and_then(Value::as_str) == Some(kind)
                && (meta("playlist_uuid").and_then(Value::as_str) == Some(playlist_uuid)
                    || meta("source_playlist_uuid").and_then(Value::as_str) == Some(playlist_uuid))
                && id != exclude
                && !protected.contains(&id)
        })
        .collect();
    candidates.sort_by_key(|stream| stream.created_at.as_ref().map(php::to_string).unwrap_or_default());
    let Some(oldest) = candidates.first() else {
        return false;
    };
    // The proxy has dropped the stream by the time it answers, so a recount reflects it
    client::stop_stream(&oldest.stream_id).await;
    true
}

/// How often, and how many times, a provider profile is picked again after evicting a stream:
/// its slot frees once the proxy's stop webhook reaches us, which lands after the stop itself
/// answers (#1904).
const RESELECT_INTERVAL: Duration = Duration::from_millis(100);
const RESELECT_ATTEMPTS: u32 = 5;

/// `selectAndReserveProfile()` again after an eviction, until a slot frees or the attempts
/// run out.
async fn reselect_after_eviction(
    pool: &Pool,
    key: Option<(i64, &str)>,
    force: bool,
    client_id: Option<&str>,
    stream_type: &str,
) -> laravel::Result<Option<(PlaylistProfile, String)>> {
    poll(RESELECT_ATTEMPTS, RESELECT_INTERVAL, || {
        profiles::select_and_reserve(pool, key, force, client_id, stream_type)
    })
    .await
}

/// `attempt` up to `attempts` times, each after waiting `interval`, until it finds something.
async fn poll<T, F, Fut>(attempts: u32, interval: Duration, mut attempt: F) -> laravel::Result<Option<T>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = laravel::Result<Option<T>>>,
{
    for _ in 0..attempts {
        laravel::task::sleep(interval).await;
        if let Some(found) = attempt().await? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// The playlists a request counts against: the item's source and the requested one (once
/// each), those with a limit.
fn capacity_playlists<'a>(source: Option<&'a Streaming>, playlist: &'a Streaming) -> Vec<&'a Streaming> {
    let mut limited: Vec<&Streaming> = Vec::new();
    for candidate in [source, Some(playlist)].into_iter().flatten() {
        if !limited.iter().any(|existing| existing.uuid() == candidate.uuid()) {
            limited.push(candidate);
        }
    }
    limited.retain(|candidate| candidate.available_streams != 0);
    limited
}

/// `applyAliasProviderUrl()`.
async fn apply_alias_provider_url(url: String, playlist: &Streaming, item_playlist: Option<&Streaming>) -> String {
    match &playlist.playlist.alias {
        Some(alias) if !url.is_empty() => {
            let config = item_playlist.and_then(|item| item.playlist.xtream_config.clone());
            alias.replace_provider_url(&url, config.as_ref())
        }
        _ => url,
    }
}

/// The provider's timezone for a catchup window: the channel's source playlist's, else the
/// requested playlist's when it's standard, else `Etc/UTC`.
fn provider_timezone(source: Option<&Streaming>, playlist: &Streaming) -> String {
    let pool = source
        .and_then(|source| source.pool.as_ref())
        .or(playlist.pool.as_ref());
    pool.and_then(|pool| {
        pool.server_timezone.clone().or_else(|| {
            pool.xtream_status
                .as_ref()
                .and_then(|status| status.get("server_info"))
                .and_then(|info| info.get("timezone"))
                .filter(|zone| !zone.is_null())
                .map(php::to_string)
        })
    })
    .unwrap_or_else(|| "Etc/UTC".into())
}

/// `getChannelUrl()`.
#[allow(clippy::too_many_arguments)]
pub async fn channel_url(
    request: &StreamRequest,
    playlist: Streaming,
    channel: StreamChannel,
    profile: Option<StreamProfile>,
    username: Option<&str>,
    playlist_auth_id: Option<i64>,
    reuse_dvr_recording: bool,
) -> Outcome {
    let mut selected = None;
    let outcome = open_channel(
        request,
        playlist,
        channel,
        profile,
        username,
        playlist_auth_id,
        reuse_dvr_recording,
        &mut selected,
    )
    .await;
    // The slot kept for a stream that isn't opened, whatever refused it
    if outcome.is_err() {
        cancel(&selected).await;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn open_channel(
    request: &StreamRequest,
    playlist: Streaming,
    channel: StreamChannel,
    profile: Option<StreamProfile>,
    username: Option<&str>,
    playlist_auth_id: Option<i64>,
    reuse_dvr_recording: bool,
    selected: &mut Option<(PlaylistProfile, String)>,
) -> Outcome {
    let proxy = Settings::load(&request.settings);
    let settings = &request.settings;
    let id = channel.id();
    let original_channel_id = id;
    let mut original_uuid = playlist.uuid().to_owned();
    let requested_channel_id = request.requested_channel_id.unwrap_or(original_channel_id);
    let source = match channel.row.playlist_id {
        Some(playlist_id) => Streaming::find(Kind::Standard, playlist_id).await?,
        None => None,
    };
    let client_id = profiles::client_identifier(request.ip.as_deref(), username);

    let pool: Option<Pool> = playlist.own_pool().cloned().or_else(|| {
        source
            .as_ref()
            .and_then(|source| source.pool.clone())
            .filter(|pool| pool.profiles_enabled)
    });
    if let Some(pool) = &pool
        && pool.uuid != original_uuid
    {
        original_uuid = pool.uuid.clone();
    }

    let is_timeshift = timeshift::is_timeshift_request(&request.input);
    let normalize = profile.is_none() && !is_timeshift && {
        let option = channel
            .proxy_options
            .as_ref()
            .and_then(|options| options.get("normalize_live_output"))
            .filter(|value| !value.is_null())
            .cloned()
            .or_else(|| {
                settings
                    .value("proxy_normalize_live_output")
                    .filter(|value| !value.is_null())
                    .cloned()
            })
            .unwrap_or_else(|| Value::Bool(crate::config::editor().normalize_live_output()));
        option == Value::Bool(true)
            && is_normalizable(
                &channel,
                Some(&source::channel_url(&channel, &playlist.playlist).await?),
            )
    };

    let session_key = is_timeshift
        .then(|| timeshift_session_key(request, original_channel_id, &original_uuid, profile.as_ref(), username));
    if let Some(key) = &session_key
        && let Some(session) = php_cache::get(key).await
        && let Some(stream_id) = session.get("stream_id").map(php::to_string)
        && client::stream_exists(&stream_id).await
    {
        return Ok(session.get("url").map(php::to_string).unwrap_or_default());
    }

    if reuse_dvr_recording && !is_timeshift {
        let recording = db::table("dvr_recordings")
            .filter(col("channel_id").eq(id) & col("status").eq("recording") & col("proxy_network_id").is_not_null())
            .order_by(col("created_at").desc())
            .value::<laravel::str::Uuid>("uuid")
            .await?;
        if let Some(uuid) = recording {
            return Ok(dvr_signed_url(&request.root_url, &uuid.to_string()));
        }
    }

    if let Some(profile) = &profile {
        let existing = find_pooled(
            settings,
            original_channel_id,
            &original_uuid,
            Some(profile.id),
            None,
            "channel",
            false,
        )
        .await;
        if let Some(existing) = &existing
            && !is_timeshift
        {
            return Ok(proxy_url(request, &proxy, existing, &profile.output_format(), username));
        }
        if profiles::is_channel_stream_active(original_channel_id, &original_uuid, "channel").await {
            profiles::clear_channel_stream_mapping(original_channel_id, &original_uuid, "channel").await;
        }
        if let Some(pool) = &pool {
            let force = pool.bypass_provider_limits;
            let channel_key = Some((original_channel_id, original_uuid.as_str()));
            *selected = profiles::select_and_reserve(pool, channel_key, force, client_id.as_deref(), "channel").await?;
            if selected.is_none() {
                if profiles::is_channel_stream_active(original_channel_id, &original_uuid, "channel").await {
                    let existing = find_pooled(
                        settings,
                        original_channel_id,
                        &original_uuid,
                        Some(profile.id),
                        None,
                        "channel",
                        false,
                    )
                    .await;
                    if let Some(existing) = &existing
                        && !is_timeshift
                    {
                        return Ok(proxy_url(request, &proxy, existing, &profile.output_format(), username));
                    }
                    profiles::clear_channel_stream_mapping(original_channel_id, &original_uuid, "channel").await;
                }
                *selected =
                    profiles::select_and_reserve(pool, channel_key, force, client_id.as_deref(), "channel").await?;
            }
            if selected.is_none() {
                return Err(Failure::Unavailable(PROFILES_FULL));
            }
        }
    } else {
        let existing = find_pooled(
            settings,
            original_channel_id,
            &original_uuid,
            None,
            None,
            "channel",
            normalize,
        )
        .await;
        if let Some(existing) = &existing
            && !is_timeshift
        {
            let url = source::channel_url(&channel, &playlist.playlist).await?;
            let mut format = format_from_url(Some(&url));
            if channel.is_vod() && (format == "hls" || format == "m3u8") {
                format = "raw".into();
            }
            return Ok(proxy_url(request, &proxy, existing, &format, username));
        }
        if profiles::is_channel_stream_active(original_channel_id, &original_uuid, "channel").await {
            profiles::clear_channel_stream_mapping(original_channel_id, &original_uuid, "channel").await;
        }
    }

    let mut playlist = playlist;
    let mut primary_url: Option<String> = None;
    let mut actual = channel.clone();

    let limited: Vec<Streaming> = capacity_playlists(source.as_ref(), &playlist)
        .into_iter()
        .cloned()
        .collect();
    if !limited.is_empty() {
        let original_playlist_uuid = playlist.uuid().to_owned();
        let mut denied = false;
        for limit in &limited {
            let recording = recording_channel_ids(limit).await?;
            let count = |live: Vec<i64>| {
                let mut ids = live;
                for id in &recording {
                    if !ids.contains(id) {
                        ids.push(*id);
                    }
                }
                ids.len() as i64
            };
            let mut active = count(client::active_live_ids(limit.uuid(), "channel").await);
            if active >= limit.available_streams {
                if proxy.stop_oldest_on_limit && evict_oldest_live(limit.uuid(), "channel", id, &recording).await {
                    active = count(client::active_live_ids(limit.uuid(), "channel").await);
                }
                if active >= limit.available_streams {
                    denied = true;
                    break;
                }
            }
        }
        if denied {
            for failover in StreamChannel::failovers(channel.id()).await? {
                let failover = failover.as_selected_failover();
                let Some(failover_playlist) = failover.effective_playlist().await? else {
                    return Err(Failure::Error(laravel::Error::msg(
                        "Attempt to read property \"available_streams\" on null",
                    )));
                };
                let has_room = failover_playlist.available_streams == 0
                    || client::count_by_metadata("playlist_uuid", failover_playlist.uuid()).await
                        < failover_playlist.available_streams;
                if has_room {
                    primary_url = Some(source::channel_url(&failover, &failover_playlist.playlist).await?);
                    playlist = failover_playlist;
                    actual = failover;
                    break;
                }
            }
            if playlist.uuid() == original_playlist_uuid {
                return Err(Failure::Unavailable(PLAYLISTS_FULL));
            }
        }
    }

    if let Some(auth_id) = playlist_auth_id
        && !viewer_within_limit(auth_id, id, &proxy).await?
    {
        return Err(Failure::Unavailable(VIEWER_FULL));
    }

    if selected.is_none()
        && let Some(pool) = &pool
    {
        let force = pool.bypass_provider_limits;
        let channel_key = Some((original_channel_id, original_uuid.as_str()));
        *selected = profiles::select_and_reserve(pool, channel_key, force, client_id.as_deref(), "channel").await?;
        if selected.is_none() {
            if profiles::is_channel_stream_active(original_channel_id, &original_uuid, "channel").await {
                let existing = find_pooled(
                    settings,
                    original_channel_id,
                    &original_uuid,
                    None,
                    None,
                    "channel",
                    normalize,
                )
                .await;
                if let Some(existing) = &existing
                    && !is_timeshift
                    && client::count_by_metadata("original_channel_id", &original_channel_id.to_string()).await > 0
                {
                    let format = format_from_url(primary_url.as_deref());
                    return Ok(proxy_url(request, &proxy, existing, &format, username));
                }
                profiles::clear_channel_stream_mapping(original_channel_id, &original_uuid, "channel").await;
            }
            if proxy.stop_oldest_on_limit
                && client::stop_oldest_by_metadata("playlist_uuid", playlist.uuid(), Some(id)).await > 0
            {
                *selected = reselect_after_eviction(pool, channel_key, force, client_id.as_deref(), "channel").await?;
            }
            if selected.is_none() {
                return Err(Failure::Unavailable(PROFILES_FULL));
            }
        }
    }

    let channel_playlist = channel.effective_playlist().await?;
    let primary_url = match primary_url {
        Some(url) => url,
        None => match (&*selected, &pool) {
            (Some((selected, _)), Some(pool)) => {
                let url = source::profile_channel_url(&channel, selected, pool, &request.root_url).await?;
                apply_alias_provider_url(url, &playlist, channel_playlist.as_ref()).await
            }
            _ => source::channel_url(&channel, &playlist.playlist).await?,
        },
    };
    if primary_url.is_empty() {
        return Err(Failure::Error(laravel::Error::msg("Channel primary URL is empty")));
    }

    let primary_url = if is_timeshift {
        let catchup = CatchupChannel {
            catchup: channel.row.catchup.clone(),
            catchup_source: channel.row.catchup_source.clone(),
        };
        match timeshift::timeshift_url(
            &request.input,
            &primary_url,
            &provider_timezone(source.as_ref(), &playlist),
            &request.timezone,
            Some(&catchup),
        ) {
            Some(url) => url,
            None => {
                return Err(Failure::Error(laravel::Error::msg(
                    "Could not parse the timeshift date",
                )));
            }
        }
    } else {
        primary_url
    };

    let mut user_agent = playlist.user_agent.clone();
    let mut headers = header_list(playlist.custom_headers.as_ref());
    let (channel_agent, channel_headers) = channel_header_overrides(&channel);
    if channel_agent
        .as_deref()
        .is_some_and(|agent| php::truthy(&Value::String(agent.to_owned())))
    {
        user_agent = channel_agent;
    }
    headers.extend(
        channel_headers
            .into_iter()
            .map(|(header, value)| json!({ "header": header, "value": value })),
    );

    let mut primary_url = primary_url;
    if let Some((url, extra)) = super::upstream::resolve(&primary_url, Some(channel.row.user_id), request).await? {
        primary_url = url;
        headers.extend(extra);
    }

    let failovers = if proxy.using_resolver {
        Failovers::Resolver(!StreamChannel::failovers(channel.id()).await?.is_empty())
    } else {
        let mut urls = Vec::new();
        for failover in StreamChannel::failovers(channel.id()).await? {
            let failover = failover.as_selected_failover();
            let url = match (&*selected, &pool) {
                (Some((selected, _)), Some(pool)) => {
                    let url = source::profile_channel_url(&failover, selected, pool, &request.root_url).await?;
                    let failover_playlist = failover.effective_playlist().await?;
                    apply_alias_provider_url(url, &playlist, failover_playlist.as_ref()).await
                }
                _ => source::channel_url(&failover, &playlist.playlist).await?,
            };
            let url = match super::upstream::resolve(&url, Some(failover.row.user_id), request).await? {
                Some((resolved, _)) => resolved,
                None => url,
            };
            if php::truthy(&Value::String(url.clone())) {
                urls.push(url);
            }
        }
        Failovers::Urls(urls)
    };

    let is_failover = actual.id() != original_channel_id;
    let actual_source_uuid = match actual.row.playlist_id {
        Some(playlist_id) => Streaming::find(Kind::Standard, playlist_id)
            .await?
            .map(|source| source.uuid().to_owned()),
        None => None,
    };
    let mut metadata = Map::new();
    metadata.insert("id".into(), Value::from(actual.id()));
    metadata.insert("channel_id".into(), Value::String(actual.id().to_string()));
    metadata.insert("type".into(), Value::String("channel".into()));
    metadata.insert("playlist_uuid".into(), Value::String(playlist.uuid().to_owned()));
    // Unlike `playlist_uuid`, which the failover resolver moves to each failover's playlist,
    // this stays: the playlist the resolver builds failover URLs for
    metadata.insert(
        "context_playlist_uuid".into(),
        Value::String(playlist.uuid().to_owned()),
    );
    if let Some(profile) = &profile {
        metadata.insert("profile_id".into(), Value::from(profile.id));
        metadata.insert("original_channel_id".into(), Value::from(original_channel_id));
        metadata.insert("requested_channel_id".into(), Value::from(requested_channel_id));
        metadata.insert("original_playlist_uuid".into(), Value::String(original_uuid.clone()));
        metadata.insert("is_failover".into(), Value::Bool(is_failover));
        metadata.insert("strict_live_ts".into(), Value::Bool(playlist.strict_live_ts));
        metadata.insert("use_sticky_session".into(), Value::Bool(playlist.use_sticky_session));
    } else {
        metadata.insert("strict_live_ts".into(), Value::Bool(playlist.strict_live_ts));
        metadata.insert("use_sticky_session".into(), Value::Bool(playlist.use_sticky_session));
        metadata.insert("original_channel_id".into(), Value::from(original_channel_id));
        metadata.insert("requested_channel_id".into(), Value::from(requested_channel_id));
        metadata.insert("original_playlist_uuid".into(), Value::String(original_uuid.clone()));
        metadata.insert("is_failover".into(), Value::Bool(is_failover));
    }
    if let Some(uuid) = actual_source_uuid {
        metadata.insert("source_playlist_uuid".into(), Value::String(uuid));
    }
    if let Some((selected, _)) = &*selected {
        metadata.insert("provider_profile_id".into(), Value::from(selected.id));
    }
    if let Some(auth_id) = playlist_auth_id {
        metadata.insert("playlist_auth_id".into(), Value::String(auth_id.to_string()));
    }
    if is_timeshift {
        metadata.insert("timeshift".into(), Value::String("true".into()));
    }

    let created = match &profile {
        Some(profile) => {
            enforce_resolver_limit(profile).await;
            create_transcoded_stream(
                &primary_url,
                profile,
                &failovers,
                user_agent.as_deref(),
                &headers,
                metadata,
                settings,
                &proxy,
                Some(channel.row.user_id),
            )
            .await
        }
        None => {
            let normalize = normalize && is_normalizable(&actual, Some(&primary_url));
            create_stream(
                &primary_url,
                &failovers,
                user_agent.as_deref(),
                &headers,
                metadata,
                normalize,
                settings,
                &proxy,
                Some(channel.row.user_id),
            )
            .await
        }
    };
    let stream_id = match created {
        Ok(stream_id) => stream_id,
        Err(error) => return Err(Failure::Error(error)),
    };
    if let Some((selected, reservation)) = &*selected {
        profiles::finalize_reservation(
            selected.id,
            reservation,
            &stream_id,
            Some((original_channel_id, &original_uuid)),
            "channel",
        )
        .await;
    }
    let url = match &profile {
        Some(profile) => proxy_url(request, &proxy, &stream_id, &profile.output_format(), username),
        None => {
            let mut format = format_from_url(Some(&primary_url));
            if actual.is_vod() && (format == "hls" || format == "m3u8") {
                format = "raw".into();
            }
            proxy_url(request, &proxy, &stream_id, &format, username)
        }
    };
    Ok(remember_timeshift(session_key.as_deref(), &stream_id, url).await)
}

async fn cancel(selected: &Option<(PlaylistProfile, String)>) {
    if let Some((profile, reservation)) = selected {
        profiles::cancel_reservation(profile.id, reservation).await;
    }
}

/// `getEpisodeUrl()`.
pub async fn episode_url(
    request: &StreamRequest,
    playlist: Streaming,
    episode: StreamEpisode,
    profile: Option<StreamProfile>,
    username: Option<&str>,
    playlist_auth_id: Option<i64>,
) -> Outcome {
    let mut selected = None;
    let outcome = open_episode(
        request,
        playlist,
        episode,
        profile,
        username,
        playlist_auth_id,
        &mut selected,
    )
    .await;
    // The slot kept for a stream that isn't opened, whatever refused it
    if outcome.is_err() {
        cancel(&selected).await;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn open_episode(
    request: &StreamRequest,
    playlist: Streaming,
    episode: StreamEpisode,
    profile: Option<StreamProfile>,
    username: Option<&str>,
    playlist_auth_id: Option<i64>,
    selected: &mut Option<(PlaylistProfile, String)>,
) -> Outcome {
    let proxy = Settings::load(&request.settings);
    let settings = &request.settings;
    super::failover_repair::repair_episode(&episode).await;

    let requested = episode.clone();
    let original_episode_id = episode.id();
    let mut original_uuid = playlist.uuid().to_owned();
    let requested_episode_id = request.requested_episode_id.unwrap_or(original_episode_id);
    let source = episode.playlist().await?;
    let client_id = profiles::client_identifier(request.ip.as_deref(), username);

    let mut pool: Option<Pool> = playlist.own_pool().cloned().or_else(|| {
        source
            .as_ref()
            .and_then(|source| source.pool.clone())
            .filter(|pool| pool.profiles_enabled)
    });
    if let Some(pool) = &pool
        && pool.uuid != original_uuid
    {
        original_uuid = pool.uuid.clone();
    }

    let mut playlist = playlist;
    let mut episode = episode;
    let mut cached_failovers: Option<Vec<StreamEpisode>> = None;

    let limited: Vec<Streaming> = capacity_playlists(source.as_ref(), &playlist)
        .into_iter()
        .cloned()
        .collect();
    if !limited.is_empty() {
        let mut denied = false;
        for limit in &limited {
            let mut active = client::active_live_ids(limit.uuid(), "episode").await.len() as i64;
            if active >= limit.available_streams {
                if proxy.stop_oldest_on_limit && evict_oldest_live(limit.uuid(), "episode", episode.id(), &[]).await {
                    active = client::active_live_ids(limit.uuid(), "episode").await.len() as i64;
                }
                if active >= limit.available_streams {
                    denied = true;
                    break;
                }
            }
        }
        if denied {
            let failovers = StreamEpisode::failovers(requested.id()).await?;
            for failover in &failovers {
                let Some(failover_playlist) = failover.playlist().await? else {
                    continue;
                };
                let has_room = failover_playlist.available_streams == 0
                    || client::count_by_metadata("playlist_uuid", failover_playlist.uuid()).await
                        < failover_playlist.available_streams;
                if has_room {
                    playlist = failover_playlist;
                    episode = failover.clone();
                    break;
                }
            }
            cached_failovers = Some(failovers);
            if episode.id() == original_episode_id {
                return Err(Failure::Unavailable(PLAYLISTS_FULL));
            }
            let episode_source = episode.playlist().await?;
            pool = playlist.own_pool().cloned().or_else(|| {
                episode_source
                    .and_then(|source| source.pool)
                    .filter(|pool| pool.profiles_enabled)
            });
        }
    }
    let id = episode.id();

    if let Some(auth_id) = playlist_auth_id
        && !viewer_within_limit(auth_id, id, &proxy).await?
    {
        return Err(Failure::Unavailable(VIEWER_FULL));
    }

    let mut url = source::episode_url(&episode, &playlist.playlist).await?;
    if url.is_empty() {
        return Err(Failure::Error(laravel::Error::msg("Episode URL is empty")));
    }
    let user_agent = playlist.user_agent.clone();
    let mut headers = header_list(playlist.custom_headers.as_ref());

    let all_failovers = match cached_failovers {
        Some(failovers) => failovers,
        None => StreamEpisode::failovers(requested.id()).await?,
    };
    let remaining: Vec<&StreamEpisode> = all_failovers
        .iter()
        .filter(|failover| failover.id() != episode.id())
        .collect();
    let failovers = if proxy.using_resolver {
        Failovers::Resolver(!remaining.is_empty())
    } else {
        let mut urls = Vec::new();
        for failover in remaining {
            let failover_url = match failover.playlist().await? {
                Some(failover_playlist) => Some(source::episode_url(failover, &failover_playlist.playlist).await?),
                None => None,
            };
            let resolved = match &failover_url {
                Some(url) => super::upstream::resolve(url, failover.row.user_id, request)
                    .await?
                    .map(|(url, _)| url),
                None => None,
            };
            if let Some(url) = resolved
                .or(failover_url)
                .filter(|url| php::truthy(&Value::String(url.clone())))
            {
                urls.push(url);
            }
        }
        Failovers::Urls(urls)
    };

    if let Some(pool) = &pool {
        let force = pool.bypass_provider_limits;
        let key = Some((original_episode_id, original_uuid.as_str()));
        *selected = profiles::select_and_reserve(pool, key, force, client_id.as_deref(), "episode").await?;
        if selected.is_none() {
            if profiles::is_channel_stream_active(original_episode_id, &original_uuid, "episode").await {
                let profile_id = profile.as_ref().map(|profile| profile.id);
                if let Some(existing) = find_pooled(
                    settings,
                    original_episode_id,
                    &original_uuid,
                    profile_id,
                    None,
                    "episode",
                    false,
                )
                .await
                {
                    if let Some(profile) = &profile {
                        return Ok(proxy_url(
                            request,
                            &proxy,
                            &existing,
                            &profile.output_format(),
                            username,
                        ));
                    }
                    let mut format = format_from_url(Some(&url));
                    if format == "hls" || format == "m3u8" {
                        format = "raw".into();
                    }
                    return Ok(proxy_url(request, &proxy, &existing, &format, username));
                }
                profiles::clear_channel_stream_mapping(original_episode_id, &original_uuid, "episode").await;
            }
            *selected = profiles::select_and_reserve(pool, key, force, client_id.as_deref(), "episode").await?;
            if selected.is_none()
                && proxy.stop_oldest_on_limit
                && client::stop_oldest_by_metadata("playlist_uuid", playlist.uuid(), Some(id)).await > 0
            {
                *selected = reselect_after_eviction(pool, key, force, client_id.as_deref(), "episode").await?;
            }
            if selected.is_none() {
                return Err(Failure::Unavailable(PROFILES_FULL));
            }
        }
        if let Some((selected, _)) = &*selected {
            let transformed = source::profile_episode_url(&episode, selected, pool, &request.root_url).await?;
            let episode_playlist = episode.playlist().await?;
            url = apply_alias_provider_url(transformed, &playlist, episode_playlist.as_ref()).await;
        }
    }

    if let Some((resolved, extra)) = super::upstream::resolve(&url, episode.row.user_id, request).await? {
        url = resolved;
        headers.extend(extra);
    }

    let actual_source_uuid = episode.playlist().await?.map(|source| source.uuid().to_owned());
    let mut metadata = Map::new();
    metadata.insert("id".into(), Value::from(episode.id()));
    metadata.insert("episode_id".into(), Value::String(episode.id().to_string()));
    metadata.insert("type".into(), Value::String("episode".into()));
    metadata.insert("playlist_uuid".into(), Value::String(playlist.uuid().to_owned()));
    // Unlike `playlist_uuid`, which the failover resolver moves to each failover's playlist,
    // this stays: the playlist the resolver builds failover URLs for
    metadata.insert(
        "context_playlist_uuid".into(),
        Value::String(playlist.uuid().to_owned()),
    );
    if let Some(profile) = &profile {
        metadata.insert("profile_id".into(), Value::from(profile.id));
    }
    metadata.insert("strict_live_ts".into(), Value::Bool(playlist.strict_live_ts));
    metadata.insert("use_sticky_session".into(), Value::Bool(playlist.use_sticky_session));
    metadata.insert("original_episode_id".into(), Value::from(original_episode_id));
    metadata.insert("requested_episode_id".into(), Value::from(requested_episode_id));
    metadata.insert("original_playlist_uuid".into(), Value::String(original_uuid.clone()));
    metadata.insert("is_failover".into(), Value::Bool(episode.id() != original_episode_id));
    if let Some(uuid) = actual_source_uuid {
        metadata.insert("source_playlist_uuid".into(), Value::String(uuid));
    }
    if let Some((selected, _)) = &*selected {
        metadata.insert("provider_profile_id".into(), Value::from(selected.id));
    }
    if let Some(auth_id) = playlist_auth_id {
        metadata.insert("playlist_auth_id".into(), Value::String(auth_id.to_string()));
    }

    if let Some(profile) = &profile {
        let provider_profile_id = selected.as_ref().map(|(selected, _)| selected.id);
        if let Some(existing) = find_pooled(
            settings,
            original_episode_id,
            &original_uuid,
            Some(profile.id),
            provider_profile_id,
            "episode",
            false,
        )
        .await
        {
            cancel(selected).await;
            return Ok(proxy_url(
                request,
                &proxy,
                &existing,
                &profile.output_format(),
                username,
            ));
        }
        let stream_id = match create_transcoded_stream(
            &url,
            profile,
            &failovers,
            user_agent.as_deref(),
            &headers,
            metadata,
            settings,
            &proxy,
            episode.row.user_id,
        )
        .await
        {
            Ok(stream_id) => stream_id,
            Err(error) => return Err(Failure::Error(error)),
        };
        if let Some((selected, reservation)) = &*selected {
            profiles::finalize_reservation(
                selected.id,
                reservation,
                &stream_id,
                Some((original_episode_id, &original_uuid)),
                "episode",
            )
            .await;
        }
        return Ok(proxy_url(
            request,
            &proxy,
            &stream_id,
            &profile.output_format(),
            username,
        ));
    }

    let stream_id = match create_stream(
        &url,
        &failovers,
        user_agent.as_deref(),
        &headers,
        metadata,
        false,
        settings,
        &proxy,
        episode.row.user_id,
    )
    .await
    {
        Ok(stream_id) => stream_id,
        Err(error) => return Err(Failure::Error(error)),
    };
    if let Some((selected, reservation)) = &*selected {
        profiles::finalize_reservation(
            selected.id,
            reservation,
            &stream_id,
            Some((original_episode_id, &original_uuid)),
            "episode",
        )
        .await;
    }
    let mut format = format_from_url(Some(&url));
    if format == "hls" || format == "m3u8" {
        format = "raw".into();
    }
    Ok(proxy_url(request, &proxy, &stream_id, &format, username))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use super::poll;

    #[tokio::test]
    async fn polling_stops_once_a_slot_frees() {
        let tries = Cell::new(0);
        let found = poll(5, Duration::from_millis(1), || {
            tries.set(tries.get() + 1);
            let freed = tries.get() == 3;
            async move { Ok(freed.then_some("profile")) }
        })
        .await
        .unwrap();
        assert_eq!((found, tries.get()), (Some("profile"), 3));
    }

    #[tokio::test]
    async fn polling_gives_up_after_its_attempts() {
        let tries = Cell::new(0);
        let found = poll(5, Duration::from_millis(1), || {
            tries.set(tries.get() + 1);
            async { Ok(None::<&str>) }
        })
        .await
        .unwrap();
        assert_eq!((found, tries.get()), (None, 5));
    }
}
