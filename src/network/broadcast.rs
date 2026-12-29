//! A network's continuous HLS broadcast (`NetworkBroadcastService`): starting it on the
//! m3u-proxy at the schedule's current position, stopping it, the worker's tick that keeps it
//! running, boot recovery, and the proxy's programme-ended and failed callbacks. The proxy
//! runs FFmpeg; this side picks the programme, the seek and the stream URL.

use laravel::db::{self, Json, Values, col};
use laravel::model::model;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::http::input::{Input, parse_str};
use crate::models::{BroadcastNetwork, NetworkContent, NetworkProgramme};
use crate::proxy::client::{self as proxy, Method};
use crate::proxy::media_server::{Integration, SubtitleInfo, TranscodeOptions};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, network_guard, pcre::Pattern};

const CHANNEL_CLASS: &str = "App\\Models\\Channel";
const EPISODE_CLASS: &str = "App\\Models\\Episode";

/// Fatal FFmpeg exit codes: the binary is missing (127), not executable (126), or the command
/// itself failed (125). These aren't retried.
const FATAL_EXIT_CODES: [i64; 3] = [125, 126, 127];
const MAX_RETRIES: i32 = 5;

/// The broadcast service, with the settings and the timezone it reads.
pub struct Broadcaster {
    timezone: TimeZone,
    settings: GeneralSettings,
}

/// A programme's content (`$programme->contentable`): the columns the stream URL reads.
#[derive(Debug, Clone)]
struct Content {
    class: &'static str,
    id: i64,
    user_id: Option<i64>,
    info: Value,
    source_episode_id: Option<i64>,
    movie_data: Value,
}

#[model(table = "channels")]
struct ContentChannel {
    id: i64,
    user_id: Option<i64>,
    info: Option<Json<Value>>,
    movie_data: Option<Json<Value>>,
}

#[model(table = "episodes")]
struct ContentEpisode {
    id: i64,
    user_id: Option<i64>,
    info: Option<Json<Value>>,
    source_episode_id: Option<i64>,
}

/// What `tick()` did.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub network_id: i64,
    pub action: &'static str,
    pub success: bool,
    pub programme: Option<String>,
    pub remaining_seconds: Option<i64>,
}

/// The broadcast state columns an update writes.
type Changes = Values;

impl Broadcaster {
    /// The service with the editor's settings and timezone.
    pub async fn load() -> laravel::Result<Self> {
        let settings = GeneralSettings::load().await?;
        Ok(Self {
            timezone: app_time::timezone(Some(&settings.timezone_name())),
            settings,
        })
    }

    #[cfg(test)]
    pub fn new(settings: GeneralSettings, timezone: TimeZone) -> Self {
        Self { timezone, settings }
    }

    // Time, as Carbon reads and writes the network's wall-clock columns.

    fn now_instant(&self) -> Timestamp {
        app_time::instant()
    }

    /// `now()` as a bound value or column: the wall clock to the second.
    fn now_column(&self) -> DateTime {
        app_time::column(self.now_instant(), &self.timezone)
    }

    /// A stored wall-clock time as the instant Carbon reads.
    fn instant(&self, at: DateTime) -> Timestamp {
        at.to_zoned_datetime(self.timezone.clone())
            .map_or_else(|_| self.now_instant(), |zoned| zoned.timestamp())
    }

    /// `now()->lt($at)`.
    fn before(&self, at: DateTime) -> bool {
        self.now_instant() < self.instant(at)
    }

    /// `$from->diffInSeconds($to, false)` cast to `int`: signed, truncated.
    fn seconds_between(from: Timestamp, to: Timestamp) -> i64 {
        let nanos = to.as_nanosecond() - from.as_nanosecond();
        (nanos / 1_000_000_000) as i64
    }

    fn in_boot_grace(&self, network: &BroadcastNetwork) -> bool {
        network
            .broadcast_boot_recovery_until
            .is_some_and(|until| self.before(until))
    }

    fn iso8601(&self, at: DateTime) -> String {
        at.to_zoned_datetime(self.timezone.clone())
            .map(|zoned| zoned.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
            .unwrap_or_default()
    }

    // The network's row.

    pub async fn find(id: i64) -> laravel::Result<Option<BroadcastNetwork>> {
        BroadcastNetwork::query()
            .filter(BroadcastNetwork::id.eq(id))
            .first()
            .await
    }

    /// `$network->refresh()`.
    async fn refresh(&self, network: &mut BroadcastNetwork) -> laravel::Result<()> {
        if let Some(fresh) = Self::find(network.id).await? {
            *network = fresh;
        }
        Ok(())
    }

    /// `$network->update([...])`: written with the model's `updated_at`, then read back.
    async fn update(&self, network: &mut BroadcastNetwork, changes: Changes) -> laravel::Result<()> {
        db::table("networks")
            .filter(col("id").eq(network.id))
            .update(changes.set("updated_at", self.now_column()))
            .await?;
        self.refresh(network).await
    }

    // The schedule (`Network::getCurrentProgramme()` and friends).

    async fn current_programme(&self, network_id: i64) -> laravel::Result<Option<NetworkProgramme>> {
        let now = self.now_column();
        NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(network_id)
                    & NetworkProgramme::start_time.le(now)
                    & NetworkProgramme::end_time.gt(now),
            )
            .first()
            .await
    }

    async fn next_programme(&self, network_id: i64) -> laravel::Result<Option<NetworkProgramme>> {
        NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(network_id) & NetworkProgramme::start_time.gt(self.now_column()))
            .order_by(NetworkProgramme::start_time.asc())
            .first()
            .await
    }

    async fn programme(id: i64) -> laravel::Result<Option<NetworkProgramme>> {
        NetworkProgramme::query()
            .filter(NetworkProgramme::id.eq(id))
            .first()
            .await
    }

    /// `getCurrentSeekPosition()`: seconds into the current programme.
    async fn current_seek_position(&self, network_id: i64) -> laravel::Result<i64> {
        Ok(match self.current_programme(network_id).await? {
            Some(current) => Self::seconds_between(self.instant(current.start_time), self.now_instant()),
            None => 0,
        })
    }

    /// `getCurrentRemainingDuration()`: seconds left in the current programme.
    async fn current_remaining_duration(&self, network_id: i64) -> laravel::Result<i64> {
        Ok(match self.current_programme(network_id).await? {
            Some(current) => Self::seconds_between(self.now_instant(), self.instant(current.end_time)),
            None => 0,
        })
    }

    /// `getPersistedBroadcastSeekForNow()`: the persisted offset plus the time since the
    /// broadcast started while its programme still airs, else the current position. `None`
    /// without a persisted reference.
    async fn persisted_seek_for_now(&self, network: &BroadcastNetwork) -> laravel::Result<Option<i64>> {
        let (Some(programme_id), Some(started_at), Some(initial_offset)) = (
            network.broadcast_programme_id.filter(|id| *id != 0),
            network.broadcast_started_at,
            network.broadcast_initial_offset_seconds,
        ) else {
            return Ok(None);
        };
        let programme = NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(network.id) & NetworkProgramme::id.eq(programme_id))
            .first()
            .await?;
        let now = self.now_instant();
        if let Some(programme) = programme
            && self.instant(programme.start_time) <= now
            && now <= self.instant(programme.end_time)
        {
            let elapsed = (now.as_nanosecond() - self.instant(started_at).as_nanosecond()) as f64 / 1e9;
            return Ok(Some((f64::from(initial_offset) + elapsed).max(0.0) as i64));
        }
        Ok(Some(self.current_seek_position(network.id).await?))
    }

    /// `hasRecentBroadcastConnection()`.
    fn has_recent_connection(&self, network: &BroadcastNetwork, window_seconds: i64) -> bool {
        network.broadcast_last_connection_at.is_some_and(|seen| {
            let cutoff = self.now_instant().as_nanosecond() - i128::from(window_seconds) * 1_000_000_000;
            self.instant(seen).as_nanosecond() >= cutoff
        })
    }

    /// `getBroadcastConnectionWindowSeconds()`.
    fn connection_window_seconds() -> i64 {
        let editor = crate::config::editor();
        (editor.broadcast_on_demand_disconnect_seconds() + editor.broadcast_on_demand_overlap_seconds()).max(1)
    }

    /// `isWaitingForConnection()`: an on-demand broadcast that was asked for, isn't running, and
    /// has had no viewer recently.
    pub fn is_waiting_for_connection(&self, network: &BroadcastNetwork) -> bool {
        network.is_on_demand()
            && network.broadcast_requested
            && !network.is_broadcasting()
            && !self.has_recent_connection(network, Self::connection_window_seconds())
    }

    /// Whether the broadcast started within the startup grace window, where local state is
    /// trusted over the proxy's status.
    fn in_startup_grace(&self, network: &BroadcastNetwork) -> bool {
        let grace = crate::config::editor()
            .broadcast_on_demand_startup_grace_seconds()
            .max(0);
        grace > 0
            && network.broadcast_started_at.is_some_and(|started| {
                let cutoff = self.now_instant().as_nanosecond() - i128::from(grace) * 1_000_000_000;
                self.instant(started).as_nanosecond() >= cutoff
            })
    }

    // Starting.

    /// `start()` / `startRequested()`: start unless an on-demand broadcast is waiting for a viewer.
    pub async fn start_requested(&self, network: &mut BroadcastNetwork) -> laravel::Result<bool> {
        self.start_internal(network, false).await
    }

    /// `startNow()`: start regardless of the on-demand wait.
    pub async fn start_now(&self, network: &mut BroadcastNetwork) -> laravel::Result<bool> {
        self.start_internal(network, true).await
    }

    /// `markConnectionSeen()`.
    pub async fn mark_connection_seen(&self, network: &mut BroadcastNetwork) -> laravel::Result<()> {
        let now = self.now_column();
        self.update(network, Values::new().set("broadcast_last_connection_at", now))
            .await
    }

    async fn start_internal(&self, network: &mut BroadcastNetwork, force: bool) -> laravel::Result<bool> {
        if !network.enabled {
            tracing::warn!(
                network_id = network.id,
                network_name = network.name,
                "Cannot start broadcast: network not enabled"
            );
            return Ok(false);
        }
        if !network.broadcast_enabled {
            tracing::warn!(
                network_id = network.id,
                network_name = network.name,
                "Cannot start broadcast: broadcast not enabled"
            );
            return Ok(false);
        }
        if !force && self.is_waiting_for_connection(network) {
            tracing::info!(
                network_id = network.id,
                network_name = network.name,
                "Broadcast start deferred - waiting for viewer connection"
            );
            return Ok(false);
        }
        if network.broadcast_schedule_enabled
            && let Some(scheduled) = network.broadcast_scheduled_start
            && self.before(scheduled)
        {
            tracing::info!(
                network_id = network.id,
                scheduled_start = self.iso8601(scheduled),
                seconds_remaining = Self::seconds_between(self.now_instant(), self.instant(scheduled)),
                "Cannot start broadcast - waiting for scheduled start time"
            );
            return Ok(false);
        }
        if self.is_process_running(network).await {
            tracing::info!(
                network_id = network.id,
                uuid = network.uuid_string(),
                "Broadcast already running via proxy"
            );
            return Ok(true);
        }

        // The current programme, else the next, else the persisted one while it still airs
        let mut programme = self.current_programme(network.id).await?;
        if programme.is_none() {
            programme = self.next_programme(network.id).await?;
            if let Some(next) = &programme {
                tracing::info!(
                    network_id = network.id,
                    next_programme_id = next.id,
                    next_programme_title = next.title,
                    next_programme_start = self.iso8601(next.start_time),
                    "No current programme, using next upcoming programme"
                );
            }
        }
        if programme.is_none()
            && let Some(persisted_id) = network.broadcast_programme_id.filter(|id| *id != 0)
        {
            match Self::programme(persisted_id).await? {
                Some(persisted) if self.instant(persisted.end_time) > self.now_instant() => {
                    tracing::info!(
                        network_id = network.id,
                        programme_id = persisted.id,
                        programme_title = persisted.title,
                        "Using persisted programme that is still airing"
                    );
                    programme = Some(persisted);
                }
                _ => self.clear_stale_programme(network, persisted_id).await?,
            }
        }

        let Some(programme) = programme else {
            if self.in_boot_grace(network) {
                tracing::warn!(
                    network_id = network.id,
                    network_name = network.name,
                    grace_period_until = network.broadcast_boot_recovery_until.map(|until| self.iso8601(until)),
                    "No programme found during boot grace period - will retry on next tick"
                );
                self.update(
                    network,
                    Values::new().set("broadcast_error", "Waiting for schedule data (boot recovery)..."),
                )
                .await?;
                return Ok(false);
            }
            tracing::warn!(network_id = network.id, "No current programme to broadcast");
            self.update(
                network,
                Values::new()
                    .set("broadcast_requested", false)
                    .set("broadcast_error", "No programme scheduled to broadcast."),
            )
            .await?;
            return Ok(false);
        };

        let seek = match self.persisted_seek_for_now(network).await? {
            Some(seek) => seek,
            None => self.current_seek_position(network.id).await?,
        };
        let remaining = self.current_remaining_duration(network.id).await?;
        // A session from an earlier failed attempt is reused so Plex isn't left with phantoms
        let session = network.broadcast_transcode_session_id.clone();

        let Some(stream_url) = self.stream_url(network, &programme, seek, session.as_deref()).await? else {
            if self.in_boot_grace(network) {
                tracing::warn!(
                    network_id = network.id,
                    network_name = network.name,
                    grace_period_until = network.broadcast_boot_recovery_until.map(|until| self.iso8601(until)),
                    "Failed to get stream URL during boot grace period - will retry on next tick"
                );
                self.update(
                    network,
                    Values::new().set("broadcast_error", "Waiting for stream URL (boot recovery)..."),
                )
                .await?;
                return Ok(false);
            }
            tracing::error!(network_id = network.id, "Failed to get stream URL");
            self.update(
                network,
                Values::new()
                    .set("broadcast_requested", false)
                    .set("broadcast_error", "Failed to get stream URL from media server."),
            )
            .await?;
            return Ok(false);
        };

        tracing::info!(
            network_id = network.id,
            programme_id = programme.id,
            programme_title = programme.title,
            programme_start = self.iso8601(programme.start_time),
            programme_end = self.iso8601(programme.end_time),
            now = app_time::iso8601(&self.timezone),
            seek_position_seconds = seek,
            seek_position_formatted = gmdate_time(seek),
            remaining_duration_seconds = remaining,
            remaining_duration_formatted = gmdate_time(remaining),
            "BROADCAST SEEK CALCULATION: {}",
            network.name
        );

        match self
            .start_via_proxy(network, stream_url, seek, remaining, &programme)
            .await?
        {
            Some(true) => {
                self.update(
                    network,
                    Values::new()
                        .set("broadcast_error", None::<String>)
                        .set("broadcast_fail_count", 0)
                        .set("broadcast_last_exit_code", None::<i16>)
                        .set("broadcast_boot_recovery_until", None::<DateTime>),
                )
                .await?;
                Ok(true)
            }
            None => {
                // Transient (the proxy can't be reached): the next tick retries
                tracing::info!(
                    network_id = network.id,
                    "Broadcast start deferred due to transient proxy failure (will retry)"
                );
                Ok(false)
            }
            Some(false) => {
                // Permanent: cleared so it doesn't stay on "Starting"
                self.update(network, Values::new().set("broadcast_requested", false))
                    .await?;
                Ok(false)
            }
        }
    }

    async fn clear_stale_programme(&self, network: &mut BroadcastNetwork, old_id: i64) -> laravel::Result<()> {
        tracing::info!(
            network_id = network.id,
            old_programme_id = old_id,
            "Clearing stale persisted programme reference (programme has ended)"
        );
        self.update(
            network,
            Values::new()
                .set("broadcast_programme_id", None::<i64>)
                .set("broadcast_initial_offset_seconds", None::<i32>),
        )
        .await
    }

    /// `startViaProxy()`: `Some(true)` when the proxy started it, `None` for a transient
    /// failure the next tick retries, `Some(false)` for a permanent one.
    async fn start_via_proxy(
        &self,
        network: &mut BroadcastNetwork,
        mut stream_url: String,
        seek: i64,
        remaining: i64,
        programme: &NetworkProgramme,
    ) -> laravel::Result<Option<bool>> {
        let start_number = network.broadcast_segment_sequence.max(0);
        let callback_url = self.callback_url();
        let is_server = network.transcode_mode == "server";

        // Emby ignores StartTimeTicks on a remux (VideoCodec=copy) URL and can't range-seek
        // it, so a remux that needs a seek becomes the seekable static stream and FFmpeg seeks
        let mut url_has_seeking = pattern("/[?&](offset|StartTimeTicks)=/").is_match(&stream_url);
        let mut rewritten_to_static = false;
        if let Some(rewritten) = remux_to_static(&stream_url) {
            stream_url = rewritten;
            url_has_seeking = false;
            rewritten_to_static = true;
        }

        // The proxy takes a `#range=` fragment as a one-shot byte offset into the static stream
        if rewritten_to_static && seek > 0 {
            self.add_range_hint(network, programme, seek, &mut stream_url).await?;
        }

        // Server transcodes seek on the media server; everything else seeks in FFmpeg
        let ffmpeg_seek = if is_server && url_has_seeking { 0 } else { seek };

        let content = self.content(programme).await?;
        let subtitle = self.subtitle_info(network, content.as_ref(), seek).await?;
        let subtitle_seek = if subtitle.server_seeked { 0 } else { seek };

        let mut payload = Map::new();
        payload.insert("stream_url".into(), json!(stream_url));
        payload.insert("seek_seconds".into(), json!(ffmpeg_seek));
        payload.insert("duration_seconds".into(), json!(remaining));
        payload.insert("segment_start_number".into(), json!(start_number));
        payload.insert("add_discontinuity".into(), json!(start_number > 0));
        self.encoding_payload(network, content.as_ref(), &mut payload).await?;
        payload.insert("subtitle_url".into(), json!(subtitle.url));
        payload.insert("subtitle_language".into(), json!(subtitle.language));
        payload.insert("subtitle_seek_seconds".into(), json!(subtitle_seek));
        payload.insert("callback_url".into(), json!(callback_url));
        payload.insert(
            "next_stream_config".into(),
            self.next_stream_config(network)
                .await?
                .map_or(Value::Null, Value::Object),
        );
        // `config('proxy.broadcast_temp_dir')` has no value in the editor's config
        payload.insert("output_dir".into(), Value::Null);
        // FFmpeg follows redirects and playlists on the proxy, which holds it to these
        if let Some(origins) = network_guard::stream_origins(Some(network.user_id)).await {
            payload.insert("private_origins".into(), json!(origins));
        }
        if let Some(headers) = self.provider_headers(network, &stream_url).await? {
            payload.insert("headers".into(), headers);
        }

        tracing::info!(
            network_id = network.id,
            network_uuid = network.uuid_string(),
            programme_id = programme.id,
            seek_seconds = seek,
            duration_seconds = remaining,
            "Starting broadcast via proxy"
        );

        let session = extract_session_id(&stream_url);
        let path = format!("/broadcast/{}/start", network.uuid_string());
        let response = match proxy::proxy_request(Method::Post, &path, Some(&Value::Object(payload))).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    network_id = network.id,
                    exception = %error,
                    "Failed to connect to proxy for broadcast (transient, will retry)"
                );
                let mut changes = Values::new().set("broadcast_error", format!("Failed to connect to proxy: {error}"));
                if let Some(session) = &session {
                    changes = changes.set("broadcast_transcode_session_id", session.clone());
                }
                self.update(network, changes).await?;
                return Ok(None);
            }
        };

        if response.successful() {
            let data = response.json::<Value>().unwrap_or(Value::Null);
            let pid = data.get("ffmpeg_pid").filter(|pid| !pid.is_null()).map(php::int);
            let now = self.now_column();
            self.update(
                network,
                Values::new()
                    .set("broadcast_started_at", now)
                    .set("broadcast_pid", pid)
                    .set("broadcast_programme_id", programme.id)
                    .set("broadcast_initial_offset_seconds", seek)
                    .set("broadcast_transcode_session_id", session),
            )
            .await?;
            let status = data
                .get("status")
                .filter(|status| !status.is_null())
                .map_or_else(|| "unknown".into(), php::to_string);
            if self.in_boot_grace(network) {
                tracing::info!(network_id = network.id, "Broadcast recovery complete");
                println!(
                    "[RECOVERY] Network {} is now broadcasting again after container restart",
                    network.id
                );
                tracing::info!(
                    network_id = network.id,
                    uuid = network.uuid_string(),
                    ffmpeg_pid = pid,
                    status,
                    recovery = "boot_recovery",
                    "Broadcast recovered via proxy"
                );
            } else {
                tracing::info!(
                    network_id = network.id,
                    uuid = network.uuid_string(),
                    ffmpeg_pid = pid,
                    status,
                    "Broadcast started via proxy"
                );
            }
            return Ok(Some(true));
        }

        let detail = response
            .json::<Value>()
            .ok()
            .and_then(|body| body.get("detail").cloned())
            .filter(|detail| !detail.is_null());
        let message = detail.map_or_else(|| response.text().into_owned(), |detail| php::to_string(&detail));
        tracing::error!(
            network_id = network.id,
            status = response.status().as_u16(),
            "Proxy returned error when starting broadcast"
        );
        self.update(
            network,
            Values::new().set("broadcast_error", format!("Proxy error: {message}")),
        )
        .await?;

        // During boot recovery a proxy error is transient, retried with the same session
        if self.in_boot_grace(network) {
            if let Some(session) = &session {
                self.update(
                    network,
                    Values::new().set("broadcast_transcode_session_id", session.clone()),
                )
                .await?;
            }
            tracing::info!(
                network_id = network.id,
                status = response.status().as_u16(),
                grace_period_until = network.broadcast_boot_recovery_until.map(|until| self.iso8601(until)),
                "Proxy error during boot grace period - treating as transient (will retry with same session)"
            );
            return Ok(None);
        }

        self.stop_orphaned_transcode_session(network, session.as_deref())
            .await?;
        Ok(Some(false))
    }

    /// The `#range=<bytes>-` hint for an Emby stream rewritten to static: the seek's share of
    /// the file's bytes.
    async fn add_range_hint(
        &self,
        network: &BroadcastNetwork,
        programme: &NetworkProgramme,
        seek: i64,
        stream_url: &mut String,
    ) -> laravel::Result<()> {
        let Some(integration) = self.network_integration(network).await? else {
            return Ok(());
        };
        if integration.kind != "emby" {
            return Ok(());
        }
        let Some(item_id) = self
            .content(programme)
            .await?
            .and_then(|content| media_server_item_id(&content))
        else {
            return Ok(());
        };
        let size = integration.stream_byte_size(&item_id).await;
        match size.as_ref().and_then(|size| {
            size.runtime_seconds
                .filter(|runtime| *runtime > 0.0)
                .map(|runtime| (size.bytes, runtime))
        }) {
            Some((bytes, runtime)) => {
                let offset = ((seek as f64 / runtime) * bytes as f64) as i64;
                tracing::debug!(
                    network_id = network.id,
                    item_id,
                    seek_seconds = seek,
                    runtime_seconds = runtime,
                    bytes,
                    offset,
                    "#range= byte offset computed for rewritten-static URL"
                );
                stream_url.push_str(&format!("#range={offset}-"));
            }
            None => tracing::warn!(
                network_id = network.id,
                item_id,
                seek_seconds = seek,
                size_meta = ?size,
                "#range= byte offset NOT computed - getStreamByteSize returned unusable data"
            ),
        }
        Ok(())
    }

    /// The payload's encoding, track and subtitle switches, shared by the start and the next
    /// programme's config.
    async fn encoding_payload(
        &self,
        network: &BroadcastNetwork,
        content: Option<&Content>,
        payload: &mut Map<String, Value>,
    ) -> laravel::Result<()> {
        let is_server = network.transcode_mode == "server";
        payload.insert("segment_duration".into(), json!(network.segment_duration));
        payload.insert("hls_list_size".into(), json!(network.hls_list_size));
        payload.insert("transcode".into(), json!(network.transcode_mode == "local"));
        payload.insert(
            "video_bitrate".into(),
            json!(
                network
                    .video_bitrate
                    .filter(|bitrate| *bitrate != 0)
                    .map(|bitrate| bitrate.to_string())
            ),
        );
        payload.insert("audio_bitrate".into(), json!(network.audio_bitrate));
        payload.insert("video_resolution".into(), json!(network.video_resolution));
        payload.insert("video_codec".into(), json!(network.video_codec));
        payload.insert("audio_codec".into(), json!(network.audio_codec));
        payload.insert("preset".into(), json!(network.transcode_preset));
        payload.insert("hwaccel".into(), json!(network.hwaccel));
        // Server mode carries the audio pick in the stream URL already
        let audio = if is_server {
            None
        } else {
            self.track_preference(network, content, "preferred_audio_track").await?
        };
        payload.insert("preferred_audio_language".into(), json!(audio));
        payload.insert(
            "subtitles_enabled".into(),
            json!(self.subtitles_enabled_for_proxy(network, content).await?),
        );
        Ok(())
    }

    /// The Plex headers the proxy sends upstream: the full session headers for a server
    /// transcode, else just the token (Plex refuses a direct file with a client identifier).
    async fn provider_headers(&self, network: &BroadcastNetwork, stream_url: &str) -> laravel::Result<Option<Value>> {
        let Some(integration) = self.network_integration(network).await? else {
            return Ok(None);
        };
        if integration.kind != "plex" {
            return Ok(None);
        }
        let query = query_of(stream_url);
        let filled = |key: &str| query.get(key).filter(|value| php::truthy(value)).cloned();
        let mut headers = Map::new();
        if network.transcode_mode == "server" {
            headers.insert("X-Plex-Product".into(), json!("Plex Web"));
            headers.insert("X-Plex-Client-Identifier".into(), json!("m3u-proxy"));
            headers.insert("X-Plex-Platform".into(), json!("Chrome"));
            headers.insert("X-Plex-Device".into(), json!("OSX"));
            if let Some(token) = filled("X-Plex-Token") {
                headers.insert("X-Plex-Token".into(), token);
            }
            if let Some(session) = filled("session") {
                headers.insert("X-Plex-Session-Identifier".into(), session.clone());
                headers.insert("X-Plex-Playback-Session-Id".into(), session);
            }
            let accept = if stream_url.contains("start.mpd") {
                "application/dash+xml"
            } else {
                "application/vnd.apple.mpegurl"
            };
            headers.insert("Accept".into(), json!(accept));
            return Ok(Some(Value::Object(headers)));
        }
        if let Some(token) = filled("X-Plex-Token") {
            headers.insert("X-Plex-Token".into(), token);
        }
        Ok((!headers.is_empty()).then_some(Value::Object(headers)))
    }

    /// `computeNextStreamConfig()`: the next programme's start config, so the proxy moves to it
    /// as soon as the current FFmpeg exits cleanly.
    async fn next_stream_config(&self, network: &BroadcastNetwork) -> laravel::Result<Option<Map<String, Value>>> {
        let Some(next) = self.next_programme(network.id).await? else {
            return Ok(None);
        };
        let Some(stream_url) = self.stream_url(network, &next, 0, None).await? else {
            tracing::debug!(
                network_id = network.id,
                next_programme_id = next.id,
                "computeNextStreamConfig: could not resolve next stream URL"
            );
            return Ok(None);
        };
        let duration = Self::seconds_between(self.instant(next.start_time), self.instant(next.end_time));
        let content = self.content(&next).await?;
        let subtitle = self.subtitle_info(network, content.as_ref(), 0).await?;

        let mut config = Map::new();
        config.insert("stream_url".into(), json!(stream_url));
        config.insert("seek_seconds".into(), json!(0));
        config.insert("duration_seconds".into(), json!(duration));
        self.encoding_payload(network, content.as_ref(), &mut config).await?;
        config.insert("subtitle_url".into(), json!(subtitle.url));
        config.insert("subtitle_language".into(), json!(subtitle.language));
        config.insert("subtitle_seek_seconds".into(), json!(0));
        config.insert("callback_url".into(), json!(self.callback_url()));
        // FFmpeg follows redirects and playlists on the proxy, which holds it to these
        if let Some(origins) = network_guard::stream_origins(Some(network.user_id)).await {
            config.insert("private_origins".into(), json!(origins));
        }
        if let Some(headers) = self.provider_headers(network, &stream_url).await? {
            config.insert("headers".into(), headers);
        }
        Ok(Some(config))
    }

    fn callback_url(&self) -> String {
        crate::proxy::streams::broadcast_callback_url(
            &self.settings,
            &crate::media::server_sync::proxy_base_url(&self.settings),
        )
    }

    // Stopping.

    /// `stop()`: the proxy's broadcast stopped and its files removed. With
    /// `preserve_playback_reference`, the current position is kept so a reconnect resumes there.
    pub async fn stop(
        &self,
        network: &mut BroadcastNetwork,
        keep_requested: bool,
        preserve_playback_reference: bool,
    ) -> laravel::Result<bool> {
        let mut resume_offset = None;
        let mut resume_programme_id = network.broadcast_programme_id;
        if preserve_playback_reference {
            resume_offset = self.persisted_seek_for_now(network).await?;
            if resume_offset.is_none() {
                let current = self.current_programme(network.id).await?;
                if current.is_none() {
                    tracing::warn!(
                        network_id = network.id,
                        network_name = network.name,
                        resume_programme_id,
                        "No active programme when preserving broadcast playback reference; seek offset will reset to 0"
                    );
                }
                resume_offset = Some(current.as_ref().map_or(0, |current| {
                    Self::seconds_between(self.instant(current.start_time), self.now_instant())
                }));
                if resume_programme_id.is_none_or(|id| id == 0) {
                    resume_programme_id = current.map(|current| current.id);
                }
            } else if resume_programme_id.is_none_or(|id| id == 0) {
                resume_programme_id = self.current_programme(network.id).await?.map(|current| current.id);
            }
        }

        self.cleanup_transcode_session(network).await?;

        let uuid = network.uuid_string();
        match proxy::proxy_request(Method::Post, &format!("/broadcast/{uuid}/stop"), None).await {
            Ok(response) if response.successful() => {
                let data = response.json::<Value>().unwrap_or(Value::Null);
                let final_segment = data.get("final_segment_number").map_or(0, php::int);
                tracing::info!(
                    network_id = network.id,
                    uuid,
                    final_segment,
                    "Broadcast stopped via proxy"
                );
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(
                network_id = network.id,
                exception = %error,
                "Failed to stop broadcast via proxy (may already be stopped)"
            ),
        }

        let mut changes = Values::new()
            .set("broadcast_pid", None::<i32>)
            .set("broadcast_requested", keep_requested)
            .set("broadcast_fail_count", 0)
            .set("broadcast_last_exit_code", None::<i16>)
            .set("broadcast_restart_locked", false)
            .set("broadcast_transcode_session_id", None::<String>);
        match resume_programme_id.filter(|id| preserve_playback_reference && *id != 0) {
            // Re-anchored at stop time so a reconnect resumes from here instead of rewinding
            Some(programme_id) => {
                changes = changes
                    .set("broadcast_started_at", self.now_column())
                    .set("broadcast_programme_id", programme_id)
                    .set("broadcast_initial_offset_seconds", resume_offset.unwrap_or(0).max(0));
            }
            None => {
                changes = changes
                    .set("broadcast_started_at", None::<DateTime>)
                    .set("broadcast_programme_id", None::<i64>)
                    .set("broadcast_initial_offset_seconds", None::<i32>)
                    .set("broadcast_segment_sequence", 0)
                    .set("broadcast_discontinuity_sequence", 0);
            }
        }
        self.update(network, changes).await?;

        if let Err(error) = proxy::proxy_request(Method::Delete, &format!("/broadcast/{uuid}"), None).await {
            tracing::warn!(
                network_id = network.id,
                exception = %error,
                "Failed to cleanup broadcast files via proxy"
            );
        }
        Ok(true)
    }

    /// `stop()` for a network that's being deleted: only the proxy's broadcast and files go.
    pub async fn stop_deleted(uuid: &str) {
        let _ = proxy::proxy_request(Method::Post, &format!("/broadcast/{uuid}/stop"), None).await;
        if let Err(error) = proxy::proxy_request(Method::Delete, &format!("/broadcast/{uuid}"), None).await {
            tracing::warn!(uuid, exception = %error, "Failed to cleanup broadcast files via proxy");
        }
    }

    /// `network:broadcast:heal`'s reset of a broadcast whose process is gone: the programme
    /// and offset stay so the restart resumes there.
    pub async fn heal(&self, network: &mut BroadcastNetwork) -> laravel::Result<()> {
        self.update(
            network,
            Values::new()
                .set("broadcast_pid", None::<i32>)
                .set("broadcast_started_at", None::<DateTime>)
                .set("broadcast_restart_locked", false)
                .set("broadcast_transcode_session_id", None::<String>),
        )
        .await
    }

    /// `restart()`: stopped, then started as requested.
    pub async fn restart(&self, network: &mut BroadcastNetwork) -> laravel::Result<bool> {
        self.stop(network, false, false).await?;
        self.refresh(network).await?;
        self.start_requested(network).await
    }

    /// `isProcessRunning()`: trusted from local state during the startup grace, else whether
    /// the proxy reports it running or starting.
    pub async fn is_process_running(&self, network: &BroadcastNetwork) -> bool {
        if network.broadcast_pid.is_some() && self.in_startup_grace(network) {
            return true;
        }
        match proxy::proxy_request(
            Method::Get,
            &format!("/broadcast/{}/status", network.uuid_string()),
            None,
        )
        .await
        {
            Ok(response) if response.successful() => {
                let data = response.json::<Value>().unwrap_or(Value::Null);
                matches!(data.get("status").and_then(Value::as_str), Some("running" | "starting"))
            }
            Ok(_) => false,
            Err(error) => {
                tracing::debug!(
                    network_id = network.id,
                    exception = %error,
                    "Could not check broadcast status via proxy"
                );
                false
            }
        }
    }

    // The media server.

    /// `$network->mediaServerIntegration`.
    async fn network_integration(&self, network: &BroadcastNetwork) -> laravel::Result<Option<Integration>> {
        match network.media_server_integration_id {
            Some(id) => find_integration(id).await,
            None => Ok(None),
        }
    }

    /// `$programme->contentable`: a channel (VOD) or an episode.
    async fn content(&self, programme: &NetworkProgramme) -> laravel::Result<Option<Content>> {
        let id = programme.contentable_id;
        Ok(match programme.contentable_type.as_str() {
            CHANNEL_CLASS => ContentChannel::query()
                .filter(ContentChannel::id.eq(id))
                .first()
                .await?
                .map(|channel| Content {
                    class: CHANNEL_CLASS,
                    id,
                    user_id: channel.user_id,
                    info: channel.info.map_or(Value::Null, |info| info.0),
                    source_episode_id: None,
                    movie_data: channel.movie_data.map_or(Value::Null, |data| data.0),
                }),
            EPISODE_CLASS => ContentEpisode::query()
                .filter(ContentEpisode::id.eq(id))
                .first()
                .await?
                .map(|episode| Content {
                    class: EPISODE_CLASS,
                    id,
                    user_id: episode.user_id,
                    info: episode.info.map_or(Value::Null, |info| info.0),
                    source_episode_id: episode.source_episode_id,
                    movie_data: Value::Null,
                }),
            _ => None,
        })
    }

    /// `getIntegrationFromContent()`: the integration in the content's image proxy URL. (The
    /// playlist fallback reads a column playlists don't have, so it never matches.)
    async fn integration_from_content(&self, content: &Content) -> laravel::Result<Option<Integration>> {
        let cover = ["cover_big", "movie_image"]
            .iter()
            .find_map(|key| content.info.get(*key).filter(|value| !value.is_null()))
            .map(php::to_string);
        let Some(id) = cover
            .filter(|cover| php::truthy(&json!(cover)))
            .and_then(|cover| pattern("#/media-server/(\\d+)/#").first_group(&cover))
        else {
            return Ok(None);
        };
        // The content's owner can write its cover URL, so it only names their own servers
        Ok(find_integration(crate::support::numbers::int(&id))
            .await?
            .filter(|integration| content.user_id == Some(integration.user_id)))
    }

    async fn integration_for(
        &self,
        network: &BroadcastNetwork,
        content: &Content,
    ) -> laravel::Result<Option<Integration>> {
        Ok(match self.network_integration(network).await? {
            Some(integration) => Some(integration),
            None => self.integration_from_content(content).await?,
        })
    }

    /// `getStreamUrl()`: the content's URL on its media server, seeked there when `seek` is
    /// set. `None` without content, an integration, an item id or a URL.
    async fn stream_url(
        &self,
        network: &BroadcastNetwork,
        programme: &NetworkProgramme,
        seek: i64,
        session_id: Option<&str>,
    ) -> laravel::Result<Option<String>> {
        let Some(content) = self.content(programme).await? else {
            return Ok(None);
        };
        let Some(integration) = self.integration_for(network, &content).await? else {
            tracing::error!(
                network_id = network.id,
                programme_id = programme.id,
                "No media server integration found"
            );
            return Ok(None);
        };
        let Some(item_id) = media_server_item_id(&content) else {
            tracing::error!(
                network_id = network.id,
                content_type = content.class,
                content_id = content.id,
                "No media server item ID found"
            );
            return Ok(None);
        };

        let is_server = network.transcode_mode == "server";
        let mut input = Input::from_map(Map::new());
        if !is_server {
            input.merge("static", json!("true"));
        }
        if is_server {
            // Server mode lets the media server pick the tracks; Local and Direct pick in FFmpeg
            for (column, param) in [
                ("preferred_audio_track", "PreferredAudioTrack"),
                ("preferred_subtitle_track", "PreferredSubtitleTrack"),
            ] {
                if let Some(track) = self
                    .track_preference(network, Some(&content), column)
                    .await?
                    .filter(|track| !track.is_empty())
                {
                    input.merge(param, json!(track));
                }
            }
        }
        if seek > 0 {
            let ticks = seek * 10_000_000;
            input.merge("StartTimeTicks", json!(ticks));
            tracing::debug!(
                network_id = network.id,
                item_id,
                seek_seconds = seek,
                seek_ticks = ticks,
                "Media server seek applied"
            );
        }

        let mut options = TranscodeOptions::default();
        if is_server {
            options.video_bitrate = network.video_bitrate.filter(|bitrate| *bitrate != 0).map(i64::from);
            options.audio_bitrate = Some(i64::from(network.audio_bitrate)).filter(|bitrate| *bitrate != 0);
            if let Some(resolution) = network
                .video_resolution
                .as_deref()
                .filter(|resolution| !resolution.is_empty())
            {
                let mut parts = resolution.split('x');
                let width = parts
                    .next()
                    .filter(|width| crate::playlist::output::m3u::php_truthy(width));
                let height = parts
                    .next()
                    .filter(|height| crate::playlist::output::m3u::php_truthy(height));
                options.max_width = width.map(crate::support::numbers::int);
                options.max_height = height.map(crate::support::numbers::int);
            }
            let hint = |value: &Option<String>| {
                value
                    .clone()
                    .filter(|value| crate::playlist::output::m3u::php_truthy(value))
            };
            options.video_codec = hint(&network.video_codec);
            options.audio_codec = hint(&network.audio_codec);
            options.preset = hint(&network.transcode_preset);
        }
        // The session id and skip-transcode flag only matter to Plex's transcoder, which
        // broadcasts never use: Plex always gives the direct file
        let _ = session_id;

        let url = match integration.kind.as_str() {
            "emby" | "jellyfin" | "plex" => {
                integration
                    .direct_stream_url_with(&input, &item_id, "ts", &options)
                    .await
            }
            "local" => self.signed_media_url("local-media", integration.id, &item_id),
            "webdav" => self.signed_media_url("webdav-media", integration.id, &item_id),
            "aiostreams" => {
                return Err(laravel::Error::msg(
                    "Direct stream URLs are not supported for AIOStreams. Use fetchStreams() instead.",
                ));
            }
            other => return Err(laravel::Error::msg(format!("Unsupported media server type: {other}"))),
        };
        Ok(Some(url).filter(|url| !url.is_empty()))
    }

    /// `generateLocalMediaStreamUrl()` / `generateWebDavStreamUrl()`: the signed relative route
    /// behind `ProxyFacade::getBaseUrl()`.
    fn signed_media_url(&self, prefix: &str, integration_id: i64, item_id: &str) -> String {
        let version = crate::config::editor().media_server_url_version();
        let unsigned = format!(
            "/{prefix}/{integration_id}/stream/{}?v={version}",
            crate::media::server_sync::route_encode(item_id)
        );
        format!(
            "{}{}",
            crate::media::server_sync::proxy_base_url(&self.settings),
            crate::support::url::signed_relative(&unsigned)
        )
    }

    /// `resolveTrackPreference()`: the content's override on the network, else the network's
    /// default. A composite `position:native_id` pick gives the native id in Server mode (the
    /// media server resolves it) and the position elsewhere (FFmpeg's `0:a:N`).
    async fn track_preference(
        &self,
        network: &BroadcastNetwork,
        content: Option<&Content>,
        column: &str,
    ) -> laravel::Result<Option<String>> {
        let mut value = None;
        if let Some(content) = content {
            let found = NetworkContent::query()
                .filter(
                    NetworkContent::network_id.eq(network.id)
                        & NetworkContent::contentable_type.eq(content.class)
                        & NetworkContent::contentable_id.eq(content.id),
                )
                .first()
                .await?;
            let overridden = found.and_then(|found| match column {
                "preferred_audio_track" => found.preferred_audio_track,
                _ => found.preferred_subtitle_track,
            });
            value = overridden.filter(|value| !value.is_empty());
        }
        let value = value.or_else(|| match column {
            "preferred_audio_track" => network.preferred_audio_track.clone(),
            _ => network.preferred_subtitle_track.clone(),
        });
        Ok(match value {
            Some(value) if value.contains(':') => {
                let (position, native) = value.split_once(':').unwrap_or((&value, ""));
                Some(
                    if network.transcode_mode == "server" {
                        native
                    } else {
                        position
                    }
                    .to_owned(),
                )
            }
            other => other,
        })
    }

    /// `subtitlesEnabledForProxy()`: a subtitle preference outside Server mode (the media
    /// server's transcode strips subtitles).
    async fn subtitles_enabled_for_proxy(
        &self,
        network: &BroadcastNetwork,
        content: Option<&Content>,
    ) -> laravel::Result<bool> {
        let preference = self
            .track_preference(network, content, "preferred_subtitle_track")
            .await?;
        Ok(preference.is_some_and(|preference| !preference.is_empty()) && network.transcode_mode != "server")
    }

    /// `subtitlesEnabledForCurrentBroadcast()`.
    pub async fn subtitles_enabled_for_current_broadcast(&self, network: &BroadcastNetwork) -> laravel::Result<bool> {
        let content = match self.current_programme(network.id).await? {
            Some(programme) => self.content(&programme).await?,
            None => None,
        };
        self.subtitles_enabled_for_proxy(network, content.as_ref()).await
    }

    /// `resolveSubtitleInfo()`: the media server's subtitle for the content, else the preferred
    /// language alone so the proxy can match an embedded stream.
    async fn subtitle_info(
        &self,
        network: &BroadcastNetwork,
        content: Option<&Content>,
        seek: i64,
    ) -> laravel::Result<SubtitleInfo> {
        let empty = SubtitleInfo {
            url: None,
            language: None,
            server_seeked: false,
        };
        let Some(content) = content else {
            return Ok(empty);
        };
        if !self.subtitles_enabled_for_proxy(network, Some(content)).await? {
            return Ok(empty);
        }
        let language = self
            .track_preference(network, Some(content), "preferred_subtitle_track")
            .await?;
        let no_sidecar = SubtitleInfo {
            url: None,
            language: language.clone(),
            server_seeked: false,
        };
        let Some(integration) = self.integration_for(network, content).await? else {
            return Ok(no_sidecar);
        };
        let Some(item_id) = media_server_item_id(content) else {
            return Ok(no_sidecar);
        };
        Ok(integration
            .subtitle_url(&item_id, seek, language.as_deref())
            .await
            .unwrap_or(no_sidecar))
    }

    /// `cleanupTranscodeSession()`: a Plex broadcast's transcode slot released.
    pub async fn cleanup_transcode_session(&self, network: &BroadcastNetwork) -> laravel::Result<()> {
        let Some(session) = network
            .broadcast_transcode_session_id
            .as_deref()
            .filter(|session| php::truthy(&json!(session)))
        else {
            return Ok(());
        };
        let Some(integration) = self.network_integration(network).await? else {
            return Ok(());
        };
        if integration.kind != "plex" {
            return Ok(());
        }
        // Plex can acknowledge the stop well before it frees the slot
        if integration.stop_transcode_session(session).await && !cfg!(test) {
            integration.wait_for_transcode_session_release(session, 6, 2).await;
        }
        Ok(())
    }

    /// `stopOrphanedTranscodeSession()`: the Plex session a failed start primed.
    async fn stop_orphaned_transcode_session(
        &self,
        network: &BroadcastNetwork,
        session: Option<&str>,
    ) -> laravel::Result<()> {
        let Some(session) = session.filter(|session| php::truthy(&json!(session))) else {
            return Ok(());
        };
        let Some(integration) = self.network_integration(network).await? else {
            return Ok(());
        };
        if integration.kind == "plex" && integration.stop_transcode_session(session).await {
            tracing::info!(
                network_id = network.id,
                "Stopped orphaned Plex transcode session after failed start"
            );
        }
        Ok(())
    }

    // The proxy's callbacks.

    /// `handleProgrammeEnded()`: the next programme recorded when the proxy already started it
    /// (`auto_transitioned`), else started here under the restart lock.
    pub async fn handle_programme_ended(&self, network: &mut BroadcastNetwork, data: &Value) -> laravel::Result<()> {
        let final_segment = data.get("final_segment_number").map_or(0, php::int);
        let duration_streamed = data.get("duration_streamed").cloned().unwrap_or(json!(0));
        let auto_transitioned = data.get("auto_transitioned").is_some_and(php::truthy);
        let new_pid = data.get("new_pid").filter(|pid| !pid.is_null()).map(php::int);
        tracing::info!(
            network_id = network.id,
            final_segment,
            duration_streamed = %duration_streamed,
            auto_transitioned,
            "Programme completed via proxy"
        );

        self.cleanup_transcode_session(network).await?;

        if auto_transitioned && let Some(new_pid) = new_pid {
            let ended = network.broadcast_programme_id;
            self.refresh(network).await?;
            // A callback before the end time still finds the programme that just ended
            let mut next = self
                .current_programme(network.id)
                .await?
                .filter(|current| Some(current.id) != ended);
            if next.is_none() {
                next = self.next_programme(network.id).await?;
            }
            let next_id = next.map(|next| next.id);
            let now = self.now_column();
            self.update(
                network,
                Values::new()
                    .set("broadcast_segment_sequence", final_segment + 1)
                    .set("broadcast_started_at", now)
                    .set("broadcast_pid", new_pid)
                    .set("broadcast_programme_id", next_id)
                    .set("broadcast_initial_offset_seconds", 0)
                    .set("broadcast_error", None::<String>)
                    .set("broadcast_fail_count", 0)
                    .set("broadcast_last_exit_code", None::<i16>)
                    .set("broadcast_transcode_session_id", None::<String>)
                    .set("broadcast_restart_locked", false),
            )
            .await?;
            self.increment_discontinuity(network).await?;
            tracing::info!(
                network_id = network.id,
                new_pid,
                next_programme_id = next_id,
                "Auto-transitioned to next programme"
            );
            return Ok(());
        }

        self.update(
            network,
            Values::new()
                .set("broadcast_segment_sequence", final_segment + 1)
                .set("broadcast_started_at", None::<DateTime>)
                .set("broadcast_pid", None::<i32>)
                .set("broadcast_programme_id", None::<i64>)
                .set("broadcast_initial_offset_seconds", None::<i32>)
                .set("broadcast_error", None::<String>)
                .set("broadcast_fail_count", 0)
                .set("broadcast_last_exit_code", None::<i16>)
                .set("broadcast_transcode_session_id", None::<String>)
                .set("broadcast_restart_locked", true),
        )
        .await?;
        self.increment_discontinuity(network).await?;
        self.refresh(network).await?;

        let next = match self.current_programme(network.id).await? {
            Some(current) => Some(current),
            None => self.next_programme(network.id).await?,
        };
        let started = match next {
            Some(next) if network.broadcast_requested => {
                tracing::info!(
                    network_id = network.id,
                    programme_id = next.id,
                    "Starting next programme via proxy"
                );
                self.start_requested(network).await.map(|_| ())
            }
            _ => {
                tracing::info!(
                    network_id = network.id,
                    broadcast_requested = network.broadcast_requested,
                    "No next programme to broadcast"
                );
                Ok(())
            }
        };
        self.update(network, Values::new().set("broadcast_restart_locked", false))
            .await?;
        started
    }

    async fn increment_discontinuity(&self, network: &mut BroadcastNetwork) -> laravel::Result<()> {
        self.update(
            network,
            Values::new().set(
                "broadcast_discontinuity_sequence",
                col("broadcast_discontinuity_sequence") + 1,
            ),
        )
        .await
    }

    /// `handleBroadcastFailed()`: the failure recorded, then a retry with exponential backoff
    /// (10s doubling to 120s, 15s for server errors) unless the exit code is fatal or the
    /// retries are spent. The proxy's detail callback and boot recovery only record the error.
    pub async fn handle_broadcast_failed(&self, network: &mut BroadcastNetwork, data: &Value) -> laravel::Result<()> {
        let error = data
            .get("error")
            .filter(|error| !error.is_null())
            .map_or_else(|| "Unknown error".into(), php::to_string);
        let exit_code = data
            .get("exit_code")
            .filter(|code| !code.is_null())
            .map_or(-1, php::int);
        let final_segment = data.get("final_segment_number").map_or(0, php::int);
        let is_detail = data.get("error_type").and_then(Value::as_str) == Some("input_error");
        let is_fatal = data
            .get("exit_code")
            .is_some_and(|code| code.is_i64() && FATAL_EXIT_CODES.contains(&exit_code));
        let is_boot_recovery = self.in_boot_grace(network);

        tracing::warn!(
            network_id = network.id,
            exit_code,
            fatal = is_fatal,
            final_segment,
            boot_recovery = is_boot_recovery,
            detail_only = is_detail,
            "Broadcast failed via proxy"
        );

        if is_detail {
            return self.update(network, Values::new().set("broadcast_error", error)).await;
        }

        // During boot recovery the tick loop is the only retry
        if is_boot_recovery {
            self.update(
                network,
                Values::new()
                    .set("broadcast_error", error)
                    .set("broadcast_last_exit_code", exit_code),
            )
            .await?;
            tracing::info!(
                network_id = network.id,
                exit_code,
                grace_period_until = network.broadcast_boot_recovery_until.map(|until| self.iso8601(until)),
                "Boot recovery: skipping callback state changes - tick loop handles retries"
            );
            return Ok(());
        }

        let fail_count = network.broadcast_fail_count + 1;
        self.cleanup_transcode_session(network).await?;
        let now = self.now_column();
        self.update(
            network,
            Values::new()
                .set(
                    "broadcast_segment_sequence",
                    final_segment.max(network.broadcast_segment_sequence),
                )
                .set("broadcast_started_at", None::<DateTime>)
                .set("broadcast_pid", None::<i32>)
                .set("broadcast_error", error.clone())
                .set("broadcast_fail_count", fail_count)
                .set("broadcast_last_failed_at", now)
                .set("broadcast_last_exit_code", exit_code)
                .set("broadcast_transcode_session_id", None::<String>),
        )
        .await?;

        let plex_bad_request = exit_code == 8
            && data.get("exit_code").is_some_and(Value::is_i64)
            && self
                .network_integration(network)
                .await?
                .is_some_and(|integration| integration.kind == "plex");
        let recent_boot_recovery = network
            .broadcast_boot_recovery_until
            .is_some_and(|until| (Self::seconds_between(self.instant(until), self.now_instant()).abs() / 60) < 10);
        if plex_bad_request {
            let additional = if recent_boot_recovery {
                " - If the container just rebooted, Plex may still be releasing the previous transcode session. This is normal and will be retried automatically."
            } else {
                " - Plex returned 400 Bad Request, likely due to an orphaned transcode session. Will retry with backoff."
            };
            self.update(
                network,
                Values::new().set("broadcast_error", format!("{error}{additional}")),
            )
            .await?;
        }

        if is_fatal {
            tracing::error!(
                network_id = network.id,
                exit_code,
                "Broadcast failed with fatal exit code - stopping retries"
            );
            self.update(
                network,
                Values::new().set("broadcast_requested", false).set(
                    "broadcast_error",
                    format!(
                        "Fatal error (exit code {exit_code}): {error}. Retries disabled - check your m3u-proxy container."
                    ),
                ),
            )
            .await?;
            return Ok(());
        }

        if fail_count >= MAX_RETRIES {
            tracing::error!(
                network_id = network.id,
                fail_count,
                max_retries = MAX_RETRIES,
                last_exit_code = exit_code,
                "Broadcast exceeded max retries - stopping"
            );
            let mut message = format!("Failed after {fail_count} retries (last exit code {exit_code}): {error}");
            if plex_bad_request {
                message.push_str(if recent_boot_recovery {
                    " - If the container just rebooted, Plex may still be releasing the previous transcode session. This is normal and should resolve in 2-3 minutes."
                } else {
                    " - Plex returned 400 Bad Request, likely due to an orphaned transcode session. Try stopping and restarting the broadcast."
                });
            }
            self.update(
                network,
                Values::new()
                    .set("broadcast_requested", false)
                    .set("broadcast_error", message),
            )
            .await?;
            return Ok(());
        }

        // The proxy already spent its own quick retries, so these start slower
        self.refresh(network).await?;
        let Some(current) = self.current_programme(network.id).await? else {
            return Ok(());
        };
        if !network.broadcast_requested {
            return Ok(());
        }
        self.update(network, Values::new().set("broadcast_restart_locked", true))
            .await?;
        let server_error = error.contains("5XX") || error.contains("Server Error");
        let base: i64 = if server_error { 15 } else { 10 };
        let backoff = (base * 2_i64.pow((fail_count - 1).max(0) as u32)).min(120);
        tracing::info!(
            network_id = network.id,
            programme_id = current.id,
            fail_count,
            backoff_seconds = backoff,
            "Attempting broadcast recovery via proxy with backoff"
        );
        laravel::task::sleep(std::time::Duration::from_secs(backoff as u64)).await;
        let started = self.start_requested(network).await.map(|_| ());
        self.update(network, Values::new().set("broadcast_restart_locked", false))
            .await?;
        started
    }

    // The worker.

    /// `getBroadcastingNetworks()`: every enabled network with broadcasting on.
    pub async fn broadcasting_networks() -> laravel::Result<Vec<BroadcastNetwork>> {
        BroadcastNetwork::query()
            .filter(BroadcastNetwork::broadcast_enabled.eq(true) & BroadcastNetwork::enabled.eq(true))
            .get()
            .await
    }

    /// `tick()`: one pass of the worker over a network. Programme transitions come from the
    /// proxy's callbacks; this restarts a broadcast that should be running, stops one that
    /// shouldn't, and idles an on-demand broadcast nobody watches.
    pub async fn tick(&self, network: &mut BroadcastNetwork) -> laravel::Result<Tick> {
        let mut result = Tick {
            network_id: network.id,
            action: "none",
            success: true,
            programme: None,
            remaining_seconds: None,
        };
        self.refresh(network).await?;

        if !network.broadcast_enabled {
            if network.broadcast_requested {
                self.stop(network, false, false).await?;
                result.action = "stopped";
            }
            return Ok(result);
        }

        if network.broadcast_schedule_enabled
            && let Some(scheduled) = network.broadcast_scheduled_start
            && self.before(scheduled)
        {
            if network.broadcast_requested && self.is_process_running(network).await {
                self.stop(network, false, false).await?;
                result.action = "stopped_waiting_for_schedule";
            } else {
                result.action = "waiting_for_scheduled_start";
            }
            return Ok(result);
        }

        // Nothing asked for and nothing left behind: no need to ask the proxy
        if !network.broadcast_requested && network.broadcast_pid.is_none() && network.broadcast_started_at.is_none() {
            result.action = "idle";
            return Ok(result);
        }

        let running = self.is_process_running(network).await;
        let programme = match self.current_programme(network.id).await? {
            Some(current) => Some(current),
            None => self.next_programme(network.id).await?,
        };
        let Some(programme) = programme else {
            if running || network.broadcast_requested {
                self.stop(network, false, false).await?;
                result.action = "stopped_no_content";
            } else {
                result.action = "no_content";
            }
            return Ok(result);
        };

        if !running && network.broadcast_requested {
            // A callback is already restarting it
            if network.broadcast_restart_locked {
                result.action = "restart_locked";
                return Ok(result);
            }
            if self.is_waiting_for_connection(network) {
                result.action = "waiting_for_connection";
                return Ok(result);
            }
            tracing::info!(
                network_id = network.id,
                programme_id = programme.id,
                "BROADCAST RECOVERY: Restarting broadcast via proxy"
            );
            let success = self.start_requested(network).await?;
            result.action = "started";
            result.success = success;
            result.programme = Some(programme.title);
            if success && !cfg!(test) {
                println!(
                    "[TICK RECOVERY] Network {} broadcast restarted successfully",
                    network.id
                );
            }
            return Ok(result);
        }

        if !running {
            result.action = "idle";
            return Ok(result);
        }

        if network.is_on_demand()
            && !self.in_startup_grace(network)
            && !self.has_recent_connection(network, Self::connection_window_seconds())
        {
            self.stop(network, true, true).await?;
            result.action = "stopped_waiting_for_connection";
            return Ok(result);
        }

        result.action = "monitoring";
        result.remaining_seconds = Some(self.current_remaining_duration(network.id).await?);
        Ok(result)
    }

    /// `performBootRecovery()`: after a restart, every broadcasting network (or the given one)
    /// is cleaned up on the proxy and marked to start again, with a four minute grace in which
    /// a missing schedule, stream URL or proxy error is retried rather than given up on.
    pub async fn perform_boot_recovery(&self, network: Option<BroadcastNetwork>) -> laravel::Result<usize> {
        let networks = match network {
            Some(network) => vec![network]
                .into_iter()
                .filter(|network| network.broadcast_enabled && network.enabled)
                .collect(),
            None => Self::broadcasting_networks().await?,
        };
        let grace_until = app_time::column(
            self.now_instant()
                .checked_add(laravel::time::SignedDuration::from_mins(4))
                .unwrap_or_else(|_| self.now_instant()),
            &self.timezone,
        );

        self.wait_for_proxy(6, 5).await;

        let mut recovered = 0;
        for mut network in networks {
            if network.broadcast_transcode_session_id.is_some() {
                self.cleanup_transcode_session(&network).await?;
            }
            let uuid = network.uuid_string();
            if let Err(error) = proxy::proxy_request(Method::Post, &format!("/broadcast/{uuid}/stop"), None).await {
                tracing::debug!(
                    network_id = network.id,
                    exception = %error,
                    "BOOT RECOVERY: Could not stop broadcast via proxy (expected if not running)"
                );
            }
            if let Err(error) = proxy::proxy_request(Method::Delete, &format!("/broadcast/{uuid}"), None).await {
                tracing::debug!(
                    network_id = network.id,
                    exception = %error,
                    "BOOT RECOVERY: Could not cleanup broadcast files via proxy"
                );
            }
            self.update(
                &mut network,
                Values::new()
                    .set("broadcast_requested", true)
                    .set("broadcast_pid", None::<i32>)
                    .set("broadcast_started_at", None::<DateTime>)
                    .set("broadcast_error", None::<String>)
                    .set("broadcast_fail_count", 0)
                    .set("broadcast_last_exit_code", None::<i16>)
                    .set("broadcast_restart_locked", false)
                    .set("broadcast_transcode_session_id", None::<String>)
                    .set("broadcast_boot_recovery_until", grace_until)
                    .set("broadcast_last_connection_at", None::<DateTime>)
                    .set("broadcast_segment_sequence", 0)
                    .set("broadcast_discontinuity_sequence", 0),
            )
            .await?;
            recovered += 1;
            tracing::info!(
                network_id = network.id,
                network_name = network.name,
                grace_period_until = self.iso8601(grace_until),
                "BOOT RECOVERY: Cleaned up and marked network for broadcast restart"
            );
        }

        if recovered > 0 {
            tracing::info!("BOOT RECOVERY: Recovered {recovered} network(s) for broadcast");
            tracing::info!("CONTAINER BOOT RECOVERY COMPLETE: Broadcasting systems are ready");
            if !cfg!(test) {
                println!("[BOOT RECOVERY] Container recovery complete - {recovered} network(s) ready for broadcasting");
            }
        }
        Ok(recovered)
    }

    /// `waitForProxy()`: polls the proxy's health until it answers.
    async fn wait_for_proxy(&self, attempts: u32, interval_seconds: u64) -> bool {
        for attempt in 1..=attempts {
            if let Ok(response) = proxy::proxy_request(Method::Get, "/health", None).await
                && response.successful()
            {
                tracing::info!(attempt, "BOOT RECOVERY: Proxy is ready");
                return true;
            }
            if attempt < attempts {
                tracing::info!("BOOT RECOVERY: Waiting for proxy to start (attempt {attempt}/{attempts})...");
                if !cfg!(test) {
                    laravel::task::sleep(std::time::Duration::from_secs(interval_seconds)).await;
                }
            }
        }
        tracing::warn!("BOOT RECOVERY: Proxy did not become ready within timeout - cleanup calls may fail");
        false
    }
}

/// `getMediaServerItemId()`: the media server id in the content's info, else an episode's
/// source id, else the VOD's movie data id.
fn media_server_item_id(content: &Content) -> Option<String> {
    item_id_of(&content.info, content.source_episode_id, &content.movie_data)
}

/// `Network::mediaServerItemIdFor()` of a content's `info`, its episode source id and its VOD
/// movie data.
pub fn item_id_of(info: &Value, source_episode_id: Option<i64>, movie_data: &Value) -> Option<String> {
    if let Some(id) = info.get("media_server_id").filter(|id| !id.is_null()) {
        return Some(php::to_string(id));
    }
    if let Some(id) = source_episode_id.filter(|id| *id != 0) {
        return Some(id.to_string());
    }
    movie_data
        .pointer("/movie_data/id")
        .filter(|id| !id.is_null())
        .map(php::to_string)
}

/// `parse_str(parse_url($url, PHP_URL_QUERY))`.
fn query_of(url: &str) -> Map<String, Value> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    without_fragment
        .split_once('?')
        .map(|(_, query)| parse_str(query))
        .unwrap_or_default()
}

/// `extractSessionIdFromUrl()`: a Plex transcode URL's `session`.
fn extract_session_id(url: &str) -> Option<String> {
    query_of(url)
        .get("session")
        .filter(|session| php::truthy(session))
        .map(php::to_string)
}

/// `startViaProxy()`'s rewrite of an Emby remux URL that seeks (which Emby silently plays
/// from the start) to the static stream, without its seek: `None` for any other URL.
pub fn remux_to_static(url: &str) -> Option<String> {
    let remux = pattern(r"/[?&]VideoCodec=copy\b/");
    if !remux.is_match(url) || !pattern("/[?&](offset|StartTimeTicks)=/").is_match(url) {
        return None;
    }
    let mut url = remux.replace_all(url, "").unwrap_or_else(|| url.to_owned());
    url = pattern("/[?&](?:offset|StartTimeTicks)=[^&]*/")
        .replace_all(&url, "")
        .unwrap_or(url);
    url = url.replace("?&", "?");
    if url.ends_with('?') {
        url = url.trim_end_matches('?').to_owned();
    }
    if !url.contains("static=") {
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str("static=true");
    }
    Some(url)
}

fn pattern(source: &str) -> Pattern {
    Pattern::compile(source).expect("a valid pattern")
}

/// `gmdate('H:i:s', $seconds)`.
fn gmdate_time(seconds: i64) -> String {
    let seconds = seconds.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

async fn find_integration(id: i64) -> laravel::Result<Option<Integration>> {
    Integration::query().filter(Integration::id.eq(id)).first().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_a_seeking_remux_to_the_static_stream() {
        assert_eq!(
            remux_to_static(
                "http://emby:8096/Videos/1/stream.ts?api_key=k&AudioStreamIndex=2&StartTimeTicks=600000000&VideoCodec=copy"
            )
            .as_deref(),
            Some("http://emby:8096/Videos/1/stream.ts?api_key=k&AudioStreamIndex=2&static=true")
        );
        assert_eq!(
            remux_to_static("http://emby:8096/Videos/1/stream.ts?StartTimeTicks=1&VideoCodec=copy").as_deref(),
            Some("http://emby:8096/Videos/1/stream.ts?static=true")
        );
        // A remux from the start and a seeking static stream stay as they are
        assert_eq!(
            remux_to_static("http://emby:8096/Videos/1/stream.ts?api_key=k&AudioStreamIndex=2&VideoCodec=copy"),
            None
        );
        assert_eq!(
            remux_to_static("http://emby:8096/Videos/1/stream.ts?api_key=k&StartTimeTicks=1&static=true"),
            None
        );
    }

    #[test]
    fn formats_seek_positions_as_gmdate() {
        assert_eq!(gmdate_time(0), "00:00:00");
        assert_eq!(gmdate_time(3725), "01:02:05");
        assert_eq!(gmdate_time(90_000), "01:00:00");
    }

    #[test]
    fn reads_plex_sessions_from_the_query() {
        assert_eq!(
            extract_session_id("http://plex/video/:/transcode/universal/start.m3u8?session=abc&X-Plex-Token=t"),
            Some("abc".into())
        );
        assert_eq!(
            extract_session_id("http://plex/library/parts/1/file.mkv?X-Plex-Token=t"),
            None
        );
    }
}
