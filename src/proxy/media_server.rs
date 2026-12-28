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
use crate::support::{json as php, network_guard};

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
            let version = crate::support::version::editor().version.clone();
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

    /// Whether the server's address is one its owner's servers may use.
    pub(crate) async fn reachable_by_owner(&self) -> bool {
        let reach_private = network_guard::servers_reach_private(Some(self.user_id)).await;
        network_guard::check_server_url(&self.base_url(), reach_private)
            .await
            .is_ok()
    }

    /// A request to this server, held to its owner's network limits.
    pub(crate) async fn guarded(&self, request: PendingRequest) -> PendingRequest {
        network_guard::server_request(request, Some(self.user_id)).await
    }

    /// `client()`: JSON API requests with the server's auth.
    pub(crate) async fn client(&self, request: PendingRequest) -> PendingRequest {
        let mut request = self
            .guarded(request)
            .await
            .timeout(Self::request_timeout().seconds())
            .accept_json();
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
            .await
            .timeout(3.seconds());
        matches!(request.await, Ok(response) if response.successful())
    }

    /// `getDirectStreamUrl($request, $itemId, $container)` without transcode options: the
    /// item's own file, empty when the server can't say (Plex) or the type has none.
    pub async fn direct_stream_url(&self, input: &Input, item_id: &str, container: &str) -> String {
        self.direct_stream_url_with(input, item_id, container, &TranscodeOptions::default())
            .await
    }

    /// `getDirectStreamUrl($request, $itemId, $container, $transcodeOptions)` for Emby,
    /// Jellyfin and Plex (Plex always gives the direct file, as broadcasts skip its transcoder).
    pub async fn direct_stream_url_with(
        &self,
        input: &Input,
        item_id: &str,
        container: &str,
        options: &TranscodeOptions,
    ) -> String {
        // m3u-proxy and FFmpeg open the URL themselves
        if !self.reachable_by_owner().await {
            return String::new();
        }
        match self.kind.as_str() {
            "emby" | "jellyfin" => self.emby_direct_url(input, item_id, container, options).await,
            "plex" => self.plex_direct_url(input, item_id).await,
            _ => String::new(),
        }
    }

    async fn emby_direct_url(
        &self,
        input: &Input,
        item_id: &str,
        container: &str,
        options: &TranscodeOptions,
    ) -> String {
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
                .await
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
        if options.is_empty() && !audio_requested {
            set_param(&mut params, "static", "true".into());
        }
        if audio_requested && options.is_empty() {
            set_param(&mut params, "VideoCodec", "copy".into());
        }
        if let Some(bitrate) = options.video_bitrate {
            set_param(&mut params, "VideoBitrate", bitrate.to_string());
        }
        if let Some(bitrate) = options.audio_bitrate {
            set_param(&mut params, "AudioBitrate", bitrate.to_string());
        }
        if let Some(width) = options.max_width {
            set_param(&mut params, "MaxWidth", width.to_string());
        }
        if let Some(height) = options.max_height {
            set_param(&mut params, "MaxHeight", height.to_string());
        }
        for (name, value) in [
            ("VideoCodec", &options.video_codec),
            ("AudioCodec", &options.audio_codec),
            ("EncoderPreset", &options.preset),
        ] {
            if let Some(value) = value
                .as_ref()
                .filter(|value| crate::playlist::output::m3u::php_truthy(value))
            {
                set_param(&mut params, name, value.clone());
            }
        }
        format!("{stream_url}?{}", http_build_query(&params))
    }

    /// `userScopedParams()`.
    fn user_scoped(&self, mut query: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
        if self.uses_user_login()
            && let Some(user) = self.server_user_id.clone().filter(|user| !user.trim().is_empty())
        {
            query.push(("UserId", user));
        }
        query
    }

    fn auth_query_param(&self) -> &'static str {
        if self.is_jellyfin() { "ApiKey" } else { "api_key" }
    }

    /// Emby's `fetchItemWithMediaStreams()`: `/Items?Ids=` with its streams and runtime, three
    /// tries 300ms apart.
    async fn emby_item_with_streams(&self, item_id: &str) -> Option<Value> {
        let query = self.user_scoped(vec![
            ("Ids", item_id.to_owned()),
            ("fields", "MediaStreams,RunTimeTicks".into()),
        ]);
        for attempt in 1..=3 {
            let response = self
                .client(client::get(format!("{}/Items", self.base_url())))
                .await
                .query(&query)
                .await;
            if let Ok(response) = response
                && response.successful()
            {
                let body = response.json::<Value>().unwrap_or(Value::Null);
                let item = body.pointer("/Items/0").cloned().unwrap_or(Value::Null);
                if !item.is_null() && item.get("MediaStreams").is_some_and(php::truthy) {
                    return Some(item);
                }
            }
            if attempt < 3 {
                laravel::task::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
        tracing::warn!(
            item_id,
            attempts = 3,
            "EmbyJellyfinService: /Items returned no usable MediaStreams after retries"
        );
        None
    }

    /// `getSubtitleUrl()`: Emby and Jellyfin's first text subtitle (the preferred position or
    /// language when given), seeked server-side when `seek_seconds` is set. Other servers have
    /// none to offer.
    pub async fn subtitle_url(
        &self,
        item_id: &str,
        seek_seconds: i64,
        preferred: Option<&str>,
    ) -> Option<SubtitleInfo> {
        if !matches!(self.kind.as_str(), "emby" | "jellyfin") {
            return None;
        }
        let item = self.emby_item_with_streams(item_id).await?;
        let Some(source_id) = item
            .pointer("/MediaSources/0/Id")
            .filter(|id| !id.is_null())
            .map(php::to_string)
        else {
            tracing::warn!(
                item_id,
                "EmbyJellyfinService: item has MediaStreams but no MediaSources, cannot build subtitle URL"
            );
            return None;
        };
        let streams = streams_of(item.get("MediaStreams"));
        let is_subtitle = |stream: &Value| stream.get("Type").and_then(Value::as_str) == Some("Subtitle");
        let flag = |stream: &Value, name: &str| stream.get(name).is_some_and(php::truthy);
        let text_streams: Vec<&Value> = streams
            .iter()
            .filter(|stream| is_subtitle(stream) && flag(stream, "IsTextSubtitleStream"))
            .collect();
        let preferred = preferred.map(str::trim).filter(|preferred| !preferred.is_empty());

        let mut chosen: Option<&Value> = None;
        if let Some(position) = preferred.filter(|preferred| preferred.bytes().all(|byte| byte.is_ascii_digit())) {
            let target = crate::support::numbers::int(position);
            let mut index = 0;
            for candidate in &streams {
                if !is_subtitle(candidate) || flag(candidate, "IsExternal") {
                    continue;
                }
                if index == target && flag(candidate, "IsTextSubtitleStream") {
                    chosen = Some(candidate);
                    break;
                }
                index += 1;
            }
        }
        if chosen.is_none()
            && let Some(language) = preferred
        {
            let language = language.to_lowercase();
            chosen = text_streams.iter().copied().find(|candidate| {
                candidate
                    .get("Language")
                    .map(php::to_string)
                    .unwrap_or_default()
                    .to_lowercase()
                    == language
            });
        }
        let stream = chosen.or_else(|| text_streams.first().copied())?;
        let index = stream.get("Index").map(php::to_string).unwrap_or_default();
        let format = stream
            .get("Codec")
            .filter(|codec| !codec.is_null())
            .map_or_else(|| "srt".into(), php::to_string);
        let seek_path = if seek_seconds > 0 {
            format!("{}/", seek_seconds * 10_000_000)
        } else {
            String::new()
        };
        Some(SubtitleInfo {
            url: Some(format!(
                "{}/Videos/{item_id}/{source_id}/Subtitles/{index}/{seek_path}Stream.{format}?{}={}",
                self.base_url(),
                self.auth_query_param(),
                self.key()
            )),
            language: stream
                .get("Language")
                .filter(|language| !language.is_null())
                .map(php::to_string),
            server_seeked: seek_seconds > 0,
        })
    }

    /// `getAvailableTracks()`: the item's embedded audio and text subtitle tracks, each keyed
    /// `"{position}:{id}"` (its place among the container's streams of that type, as FFmpeg's
    /// `0:a:N` counts them, then the server's own index). External streams take no place, and
    /// bitmap subtitles take one but aren't offered. Other servers have none to list.
    pub async fn available_tracks(&self, item_id: &str) -> Tracks {
        let mut tracks = Tracks::default();
        let mut positions = [0usize; 2];
        match self.kind.as_str() {
            "emby" | "jellyfin" => {
                let Some(item) = self.emby_item_with_streams(item_id).await else {
                    return tracks;
                };
                for stream in streams_of(item.get("MediaStreams")) {
                    let slot = match php::to_string(stream.get("Type").unwrap_or(&Value::Null))
                        .to_lowercase()
                        .as_str()
                    {
                        "audio" => 0,
                        "subtitle" => 1,
                        _ => continue,
                    };
                    if stream.get("IsExternal").is_some_and(php::truthy) {
                        continue;
                    }
                    let position = positions[slot];
                    positions[slot] += 1;
                    if slot == 1 && !stream.get("IsTextSubtitleStream").is_some_and(php::truthy) {
                        continue;
                    }
                    let language = stream
                        .get("Language")
                        .filter(|value| !value.is_null())
                        .map(php::to_string);
                    let label = ["DisplayTitle", "Title"]
                        .iter()
                        .find_map(|key| stream.get(*key).filter(|value| !value.is_null()).map(php::to_string))
                        .or_else(|| language.clone())
                        .unwrap_or_else(|| "Unknown".to_owned());
                    let index = php::to_string(stream.get("Index").unwrap_or(&Value::Null));
                    tracks.push(slot, format!("{position}:{index}"), label);
                }
            }
            "plex" => {
                let Ok(response) = self
                    .client(client::get(format!("{}/library/metadata/{item_id}", self.base_url())))
                    .await
                    .await
                else {
                    return tracks;
                };
                if !response.successful() {
                    return tracks;
                }
                let data = response.json::<Value>().unwrap_or(Value::Null);
                for stream in streams_of(data.pointer("/MediaContainer/Metadata/0/Media/0/Part/0/Stream")) {
                    let slot = match stream.get("streamType").map(php::int) {
                        Some(2) => 0,
                        Some(3) => 1,
                        _ => continue,
                    };
                    let text = |key: &str| stream.get(key).filter(|value| !value.is_null()).map(php::to_string);
                    let language = text("language").or_else(|| text("languageCode"));
                    let label = text("extendedDisplayTitle")
                        .or_else(|| text("displayTitle"))
                        .or_else(|| text("title"))
                        .or_else(|| language.clone())
                        .unwrap_or_else(|| "Unknown".to_owned());
                    if text("key").is_some_and(|key| !key.is_empty()) || label.to_lowercase().contains("external") {
                        continue;
                    }
                    let position = positions[slot];
                    positions[slot] += 1;
                    let codec = text("codec").unwrap_or_default().to_lowercase();
                    if slot == 1 && !["srt", "subrip", "ass", "ssa", "webvtt", "text"].contains(&codec.as_str()) {
                        continue;
                    }
                    let id = stream.get("id").map(php::int).unwrap_or(0);
                    tracks.push(slot, format!("{position}:{id}"), label);
                }
            }
            _ => {}
        }
        tracks
    }

    /// `getStreamByteSize()`: Emby and Jellyfin's static stream size (a HEAD) and the item's
    /// runtime, remembered per item and server for the life of the process.
    pub async fn stream_byte_size(&self, item_id: &str) -> Option<ByteSize> {
        static CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, ByteSize>>> =
            std::sync::LazyLock::new(Default::default);
        if !matches!(self.kind.as_str(), "emby" | "jellyfin") {
            return None;
        }
        let key = format!("{item_id}:{}", self.base_url());
        if let Some(found) = CACHE.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
            return Some(found);
        }
        // Jellyfin authenticates through the Authorization header alone
        let mut query = vec![("static", "true".to_owned())];
        if !self.is_jellyfin() {
            query.push(("api_key", self.key()));
        }
        let mut request = self
            .guarded(client::head(format!("{}/Videos/{item_id}/stream.ts", self.base_url())))
            .await
            .timeout(10.seconds())
            .query(&query);
        for (name, value) in self.auth_headers() {
            request = request.header(&name, value);
        }
        let response = match request.await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(item_id, error = %error, "EmbyJellyfinService: Failed to read stream byte size");
                return None;
            }
        };
        if !response.successful() {
            return None;
        }
        let bytes = response
            .header("Content-Length")
            .filter(|bytes| crate::support::numbers::numeric(bytes).is_some())
            .map(crate::support::numbers::int)?;
        let item = self.emby_item_with_streams(item_id).await;
        let runtime_ticks = item
            .as_ref()
            .and_then(|item| item.get("RunTimeTicks"))
            .filter(|ticks| !ticks.is_null())
            .map(php::int);
        let meta = ByteSize {
            bytes,
            runtime_ticks,
            runtime_seconds: runtime_ticks.map(|ticks| ticks as f64 / 10_000_000.0),
        };
        if let Ok(mut cache) = CACHE.lock() {
            cache.insert(key, meta.clone());
        }
        Some(meta)
    }

    /// Plex's `stopTranscodeSession()`: releases a server-side transcode slot.
    pub async fn stop_transcode_session(&self, session_id: &str) -> bool {
        let response = self
            .guarded(client::get(format!(
                "{}/video/:/transcode/universal/stop",
                self.base_url()
            )))
            .await
            .timeout(10.seconds())
            .header("X-Plex-Token", self.key())
            .header("X-Plex-Client-Identifier", "m3u-proxy")
            .query([("session", session_id)])
            .await;
        match response {
            Ok(response) if response.successful() => {
                tracing::info!(session_id, "Plex transcode session stopped");
                true
            }
            Ok(response) => {
                tracing::warn!(
                    session_id,
                    status = response.status().as_u16(),
                    "Failed to stop Plex transcode session"
                );
                false
            }
            Err(error) => {
                tracing::warn!(session_id, exception = %error, "Error stopping Plex transcode session (may already be stopped)");
                false
            }
        }
    }

    /// Plex's `waitForTranscodeSessionRelease()`: polls `/transcode/sessions` until the session
    /// is gone.
    pub async fn wait_for_transcode_session_release(
        &self,
        session_id: &str,
        attempts: u32,
        interval_seconds: u64,
    ) -> bool {
        for attempt in 1..=attempts {
            let response = self
                .guarded(client::get(format!("{}/transcode/sessions", self.base_url())))
                .await
                .timeout(5.seconds())
                .header("X-Plex-Token", self.key())
                .accept_json()
                .await;
            match response {
                Ok(response) if response.successful() => {
                    let body = response.json::<Value>().unwrap_or(Value::Null);
                    let sessions = streams_of(body.pointer("/MediaContainer/Metadata"));
                    let still_active = sessions.iter().any(|session| {
                        session.pointer("/Session/id").and_then(Value::as_str) == Some(session_id)
                            || session.get("key").and_then(Value::as_str) == Some(session_id)
                    });
                    if !still_active {
                        tracing::info!(session_id, attempt, "Plex transcode session confirmed released");
                        return true;
                    }
                    tracing::debug!(
                        session_id,
                        attempt,
                        active_sessions = sessions.len(),
                        "Plex transcode session still active, waiting..."
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(session_id, attempt, exception = %error, "Error polling Plex transcode sessions");
                }
            }
            if attempt < attempts {
                laravel::task::sleep(std::time::Duration::from_secs(interval_seconds)).await;
            }
        }
        tracing::warn!(
            session_id,
            max_attempts = attempts,
            "Timed out waiting for Plex transcode session release"
        );
        false
    }

    async fn plex_direct_url(&self, input: &Input, item_id: &str) -> String {
        let base = self.base_url();
        let Ok(response) = self
            .client(client::get(format!("{base}/library/metadata/{item_id}")))
            .await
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

/// The server-side transcode options of `getDirectStreamUrl()` (its internal
/// `skip_plex_transcode` and `session_id` flags left out, as Emby ignores them).
#[derive(Debug, Clone, Default)]
pub struct TranscodeOptions {
    pub video_bitrate: Option<i64>,
    pub audio_bitrate: Option<i64>,
    pub max_width: Option<i64>,
    pub max_height: Option<i64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub preset: Option<String>,
}

impl TranscodeOptions {
    fn is_empty(&self) -> bool {
        self.video_bitrate.is_none()
            && self.audio_bitrate.is_none()
            && self.max_width.is_none()
            && self.max_height.is_none()
            && self.video_codec.is_none()
            && self.audio_codec.is_none()
            && self.preset.is_none()
    }
}

/// What `getSubtitleUrl()` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleInfo {
    pub url: Option<String>,
    pub language: Option<String>,
    pub server_seeked: bool,
}

/// What `getStreamByteSize()` returns.
/// An item's audio and subtitle tracks (`getAvailableTracks()`), each a value and its label.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tracks {
    pub audio: Vec<(String, String)>,
    pub subtitle: Vec<(String, String)>,
}

impl Tracks {
    fn push(&mut self, slot: usize, index: String, label: String) {
        let list = if slot == 0 { &mut self.audio } else { &mut self.subtitle };
        list.push((index, label));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ByteSize {
    pub bytes: i64,
    pub runtime_ticks: Option<i64>,
    pub runtime_seconds: Option<f64>,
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
