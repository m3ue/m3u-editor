//! Media server integrations as streaming reaches them (`MediaServerService::make()`): an
//! Emby, Jellyfin or Plex item's direct stream URL (`getDirectStreamUrl()`), and whether
//! the server answers right now (`isReachable()`). The library scan
//! (`media::library_refresh`) uses the same client, and the Plex DVR channel sync
//! (`media::plex_dvr`) the same table.

use laravel::db::Json;
use laravel::http::client::{self, PendingRequest};
use laravel::model::model;
use laravel::time::{Timestamp, ToSpan};
use serde_json::Value;

use crate::http::input::Input;
use crate::support::json as php;

/// The editor's `media_server_integrations` table, as streaming reads it.
#[model(table = "media_server_integrations")]
pub struct Integration {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[column("type")]
    pub kind: String,
    pub enabled: bool,
    pub host: Option<String>,
    pub port: Option<i32>,
    pub ssl: bool,
    pub api_key: Option<String>,
    pub auth_method: Option<String>,
    pub server_user_id: Option<String>,
    pub server_username: Option<String>,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    pub playlist_id: Option<i64>,
    pub plex_management_enabled: bool,
    pub plex_dvr_id: Option<String>,
    pub plex_dvr_tuners: Option<Json<Value>>,
    pub updated_at: Option<Timestamp>,
}

impl Integration {
    /// The `base_url` accessor: an IPv6 host in brackets, the port always given.
    pub fn base_url(&self) -> String {
        let protocol = if self.ssl { "https" } else { "http" };
        let host = self.host.clone().unwrap_or_default();
        let host = if host.contains(':') {
            format!("[{}]", host.trim_matches(['[', ']']))
        } else {
            host
        };
        let port = self.port.map(|port| port.to_string()).unwrap_or_default();
        format!("{protocol}://{host}:{port}")
    }

    fn key(&self) -> String {
        self.api_key.clone().unwrap_or_default()
    }

    fn is_jellyfin(&self) -> bool {
        self.kind == "jellyfin"
    }

    /// `usesUserLogin()`.
    pub(crate) fn uses_user_login(&self) -> bool {
        matches!(self.kind.as_str(), "emby" | "jellyfin") && self.auth_method.as_deref() == Some("user")
    }

    /// `deviceId()`.
    fn device_id(&self) -> String {
        if self.uses_user_login()
            && let Some(username) = self.server_username.as_deref().filter(|name| !name.trim().is_empty())
        {
            let key = laravel::config().app.key.clone().unwrap_or_default();
            let seed = format!(
                "m3u-editor:user:{key}|{}|{}",
                self.base_url().trim_end_matches('/'),
                username.to_lowercase()
            );
            return crate::support::hash::sha1(&seed)[..32].to_owned();
        }
        crate::support::hash::sha1(&format!("m3u-editor:{}", self.id))[..32].to_owned()
    }

    /// `authHeaders()` for Emby/Jellyfin.
    pub(crate) fn auth_headers(&self) -> Vec<(String, String)> {
        if self.is_jellyfin() {
            let version = crate::support::version::dev_config("version").unwrap_or_else(|| "1.0.0".into());
            return vec![(
                "Authorization".into(),
                format!(
                    "MediaBrowser Token=\"{}\", Client=\"m3u editor\", Device=\"m3u editor\", DeviceId=\"{}\", Version=\"{version}\"",
                    self.key(),
                    self.device_id()
                ),
            )];
        }
        vec![("X-Emby-Token".into(), self.key())]
    }

    pub(crate) fn request_timeout() -> i64 {
        std::env::var("MEDIA_SERVER_REQUEST_TIMEOUT")
            .ok()
            .map_or(30, |timeout| crate::support::numbers::int(&timeout))
    }

    /// `client()`: JSON API requests with the server's auth.
    pub(crate) fn client(&self, request: PendingRequest) -> PendingRequest {
        let mut request = request.timeout(Self::request_timeout().seconds()).accept_json();
        if self.kind == "plex" {
            request = request.header("X-Plex-Token", self.key());
        } else {
            for (name, value) in self.auth_headers() {
                request = request.header(&name, value);
            }
        }
        request
    }

    /// `isReachable()`: a quick probe with short timeouts and no retries.
    pub async fn is_reachable(&self) -> bool {
        let path = if self.kind == "plex" {
            "/identity"
        } else {
            "/System/Info/Public"
        };
        let request = self
            .client(client::get(format!("{}{path}", self.base_url())))
            .timeout(3.seconds());
        matches!(request.await, Ok(response) if response.successful())
    }

    /// `getDirectStreamUrl($request, $itemId, $container)` without transcode options: the
    /// item's own file, empty when the server can't say (Plex) or the type has none.
    pub async fn direct_stream_url(&self, input: &Input, item_id: &str, container: &str) -> String {
        match self.kind.as_str() {
            "emby" | "jellyfin" => self.emby_direct_url(input, item_id, container).await,
            "plex" => self.plex_direct_url(input, item_id).await,
            _ => String::new(),
        }
    }

    async fn emby_direct_url(&self, input: &Input, item_id: &str, container: &str) -> String {
        let base = self.base_url();
        let stream_url = format!("{base}/Videos/{item_id}/stream.{container}");
        let mut params: Vec<(String, String)> =
            vec![(if self.is_jellyfin() { "ApiKey" } else { "api_key" }.into(), self.key())];
        let mut audio_requested = input.has("AudioStreamIndex");
        if input.has("PreferredAudioTrack") || input.has("PreferredSubtitleTrack") {
            let mut query: Vec<(&str, String)> = vec![("Fields", "MediaSources".into())];
            if self.uses_user_login()
                && let Some(user) = self.server_user_id.clone().filter(|user| !user.trim().is_empty())
            {
                query.push(("UserId", user));
            }
            let response = self
                .client(client::get(format!("{base}/Items/{item_id}")))
                .query(&query)
                .await;
            if let Ok(response) = response
                && response.successful()
            {
                let data = response.json::<Value>().unwrap_or(Value::Null);
                let sources = data.get("MediaSources").cloned().unwrap_or(Value::Null);
                if input.has("PreferredAudioTrack")
                    && let Some(index) = emby_stream_index(&sources, "Audio", &input_text(input, "PreferredAudioTrack"))
                {
                    set_param(&mut params, "AudioStreamIndex", index.to_string());
                    audio_requested = true;
                }
                if input.has("PreferredSubtitleTrack")
                    && let Some(index) =
                        emby_stream_index(&sources, "Subtitle", &input_text(input, "PreferredSubtitleTrack"))
                {
                    set_param(&mut params, "SubtitleStreamIndex", index.to_string());
                }
            }
        }
        for name in ["StartTimeTicks", "AudioStreamIndex", "SubtitleStreamIndex"] {
            if input.has(name) {
                set_param(&mut params, name, input_text(input, name));
            }
        }
        if !audio_requested {
            set_param(&mut params, "static", "true".into());
        } else {
            set_param(&mut params, "VideoCodec", "copy".into());
        }
        format!("{stream_url}?{}", http_build_query(&params))
    }

    async fn plex_direct_url(&self, input: &Input, item_id: &str) -> String {
        let base = self.base_url();
        let Ok(response) = self
            .client(client::get(format!("{base}/library/metadata/{item_id}")))
            .await
        else {
            return String::new();
        };
        if !response.successful() {
            return String::new();
        }
        let data = response.json::<Value>().unwrap_or(Value::Null);
        let metadata = data
            .get("MediaContainer")
            .and_then(|container| container.get("Metadata"))
            .and_then(|items| items.get(0))
            .cloned()
            .unwrap_or(Value::Null);
        let Some(part_key) = metadata
            .pointer("/Media/0/Part/0/key")
            .filter(|key| !key.is_null())
            .map(php::to_string)
        else {
            return String::new();
        };
        let stream_url = format!("{base}{part_key}");
        let mut params: Vec<(String, String)> = vec![("X-Plex-Token".into(), self.key())];
        if input.has("AudioStreamIndex") {
            set_param(&mut params, "audioStreamID", input_text(input, "AudioStreamIndex"));
        }
        if input.has("SubtitleStreamIndex") {
            set_param(
                &mut params,
                "subtitleStreamID",
                input_text(input, "SubtitleStreamIndex"),
            );
        }
        if input.has("PreferredAudioTrack")
            && let Some(id) = plex_stream_id(&metadata, 2, &input_text(input, "PreferredAudioTrack"))
        {
            set_param(&mut params, "audioStreamID", id);
        }
        if input.has("PreferredSubtitleTrack")
            && let Some(id) = plex_stream_id(&metadata, 3, &input_text(input, "PreferredSubtitleTrack"))
        {
            set_param(&mut params, "subtitleStreamID", id);
        }
        format!("{stream_url}?{}", http_build_query(&params))
    }
}

fn input_text(input: &Input, key: &str) -> String {
    input.get(key).map(php::to_string).unwrap_or_default()
}

/// `$params[$name] = $value`: replaced in place when set already.
fn set_param(params: &mut Vec<(String, String)>, name: &str, value: String) {
    match params.iter_mut().find(|(existing, _)| existing == name) {
        Some(entry) => entry.1 = value,
        None => params.push((name.to_owned(), value)),
    }
}

/// `http_build_query()` of string values.
pub fn http_build_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                crate::support::url::urlencode(name),
                crate::support::url::urlencode(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn streams_of(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// Emby's `resolvePreferredStreamIndex()`: a numeric preference as is, else the first stream
/// of the type matching it exactly, then by substring.
fn emby_stream_index(sources: &Value, kind: &str, preference: &str) -> Option<i64> {
    let preference = preference.trim();
    if preference.is_empty() {
        return None;
    }
    if crate::support::numbers::numeric(preference).is_some() {
        return Some(crate::support::numbers::int(preference));
    }
    let wanted = preference.to_lowercase();
    let typed: Vec<Value> = streams_of(sources.get(0).and_then(|source| source.get("MediaStreams")))
        .into_iter()
        .filter(|stream| {
            stream
                .get("Type")
                .map(php::to_string)
                .unwrap_or_default()
                .to_lowercase()
                == kind.to_lowercase()
        })
        .collect();
    let fields = ["Language", "DisplayLanguage", "Title", "DisplayTitle"];
    let index = |stream: &Value| stream.get("Index").filter(|index| !index.is_null()).map(php::int);
    for exact in [true, false] {
        for stream in &typed {
            for field in fields {
                let value = stream.get(field).map(php::to_string).unwrap_or_default().to_lowercase();
                if (exact && value == wanted) || (!exact && value.contains(&wanted)) {
                    return index(stream);
                }
            }
        }
    }
    None
}

/// Plex's `resolvePreferredStreamId()`.
fn plex_stream_id(metadata: &Value, stream_type: i64, preference: &str) -> Option<String> {
    let preference = preference.trim();
    if preference.is_empty() {
        return None;
    }
    if preference.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(preference.to_owned());
    }
    let wanted = preference.to_lowercase();
    let typed: Vec<Value> = streams_of(metadata.pointer("/Media/0/Part/0/Stream"))
        .into_iter()
        .filter(|stream| stream.get("streamType").map_or(0, php::int) == stream_type)
        .collect();
    let fields = [
        "languageCode",
        "language",
        "title",
        "displayTitle",
        "extendedDisplayTitle",
    ];
    for exact in [true, false] {
        for stream in &typed {
            for field in fields {
                let value = stream.get(field).map(php::to_string).unwrap_or_default().to_lowercase();
                if (exact && value == wanted) || (!exact && value.contains(&wanted)) {
                    let id = stream.get("id").map(php::to_string).unwrap_or_default();
                    return Some(id).filter(|id| !id.is_empty());
                }
            }
        }
    }
    None
}
