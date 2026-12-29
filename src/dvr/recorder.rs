//! `DvrRecorderService::start()` and `resume()`: a scheduled recording's capture started as a
//! DVR broadcast on the m3u-proxy (which runs ffmpeg, keeps every HLS segment and calls back
//! when the recording ends), or a running recording's capture restarted after the proxy lost
//! it.

use laravel::db::{Values, col};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::json;

use super::recording::{Recording, Setting};
use crate::http::input::Input;
use crate::notifications::{Notification, existing_user};
use crate::playlist::output::Kind;
use crate::playlist::output::m3u::Environment;
use crate::proxy::client;
use crate::proxy::playlist::Streaming;
use crate::proxy::source::StreamChannel;
use crate::proxy::streams::{self, Failure, StreamRequest};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, network_guard, strings, url};

/// `start()`: the broadcast started, then the recording marked as recording (one more attempt
/// at this airing) with its owner told. A recording no longer scheduled is left alone.
pub async fn start(recording: &Recording, settings: &GeneralSettings) -> laravel::Result<()> {
    if recording.status != "scheduled" {
        tracing::warn!(
            recording_id = recording.id,
            status = %recording.status,
            "DVR start skipped - recording not in SCHEDULED state"
        );
        return Ok(());
    }
    let Some(setting) = Setting::find(recording.dvr_setting_id).await? else {
        return Err(laravel::Error::msg(format!(
            "DvrSetting not found for recording {}",
            recording.id
        )));
    };
    let timezone = settings.timezone();
    let (stream_url, origins) = capture_url(recording, settings).await?;
    tracing::info!(recording_id = recording.id, title = %recording.title, stream_url, "DVR: Starting proxy broadcast");

    let network_id = start_broadcast(recording, &setting, &stream_url, origins, settings).await?;
    let now = laravel::now().timestamp();
    Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("status", "recording")
                .set("actual_start", app_time::to_second(now))
                .set("proxy_network_id", network_id.clone())
                .set("attempt_count", recording.attempt_count + 1)
                .set("updated_at", app_time::column(now, &timezone)),
        )
        .await?;
    super::events::broadcast_status(recording.id, None, &timezone).await;
    tracing::info!(
        recording_id = recording.id,
        proxy_network_id = network_id,
        title = %recording.title,
        "DVR: Proxy broadcast started"
    );

    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::success()
            .title("Recording Started")
            .body(recording.title.clone())
            .send_to(user_id)
            .await?;
    }
    recording
        .notify_tv(Some(&setting), "Recording Started", "info", &timezone)
        .await
}

/// `resume()`: the capture of a recording the proxy no longer runs (typically after the proxy
/// restarted) started again into the same segments, for what's left of the airing. The same
/// airing attempt, so the attempt count stays.
pub async fn resume(recording: &Recording, settings: &GeneralSettings) -> laravel::Result<()> {
    if recording.status != "recording" {
        return Ok(());
    }
    let Some(setting) = Setting::find(recording.dvr_setting_id).await? else {
        return Err(laravel::Error::msg(format!(
            "DvrSetting not found for recording {}",
            recording.id
        )));
    };
    let (stream_url, origins) = capture_url(recording, settings).await?;
    tracing::warn!(
        recording_id = recording.id,
        proxy_network_id = recording.proxy_network_id.as_deref(),
        title = %recording.title,
        "DVR: Resuming recording missing from the proxy"
    );
    let network_id = start_broadcast(recording, &setting, &stream_url, origins, settings).await?;
    if recording.proxy_network_id.as_deref() != Some(network_id.as_str()) {
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(Values::new().set("proxy_network_id", network_id).set(
                "updated_at",
                app_time::column(laravel::now().timestamp(), &settings.timezone()),
            ))
            .await?;
    }
    Ok(())
}

/// `resolveCaptureUrl()`: where the proxy captures from (and the private origins the capture
/// may reach, [`network_guard::stream_origins`]), saved (quietly) as the recording's
/// `stream_url` when it changed.
///
/// A stream the proxy already has open for the channel comes first, so the recording shares
/// its provider connection (a second one can trip a provider's connection limit) without
/// reserving a provider profile. Otherwise a channel whose playlist pools provider profiles
/// goes through the proxy's profile selection like a live viewer, falling back to the raw
/// channel URL when that fails (so DVR wins over the pool's limit, for now).
async fn capture_url(
    recording: &Recording,
    settings: &GeneralSettings,
) -> laravel::Result<(String, Option<Vec<String>>)> {
    let channel = match recording.channel_id {
        Some(id) => StreamChannel::find(id, false).await?,
        None => None,
    };
    let active = match &channel {
        Some(channel) => streams::active_stream_url_for_channel(channel.id()).await,
        None => None,
    };
    // The proxy's own URLs, which it made for a stream already held to its owner's reach
    let mut from_proxy = false;
    let stream_url = if let Some(active) = active {
        tracing::info!(
            recording_id = recording.id,
            proxy_url = active,
            "DVR: Piggybacking off existing stream"
        );
        from_proxy = true;
        Some(active)
    } else if let Some(channel) = channel {
        let raw = channel
            .row
            .url_custom
            .clone()
            .or_else(|| channel.row.url.clone())
            .or_else(|| recording.stream_url.clone());
        let source = match channel.row.playlist_id {
            Some(id) => Streaming::find(Kind::Standard, id).await?,
            None => None,
        };
        match source.filter(|source| source.pool.as_ref().is_some_and(|pool| pool.profiles_enabled)) {
            Some(source) => {
                let username = laravel::db::table("users")
                    .filter(col("id").eq(recording.user_id))
                    .value::<String>("name")
                    .await?;
                let request = console_request(settings);
                // A resumed recording is already marked as recording, so it would be handed
                // its own playlist as its source
                let reuse_dvr_recording = recording.status != "recording";
                match streams::channel_url(
                    &request,
                    source,
                    channel,
                    None,
                    username.as_deref(),
                    None,
                    reuse_dvr_recording,
                )
                .await
                {
                    Ok(url) if !strings::falsy(&url) => {
                        from_proxy = true;
                        Some(url)
                    }
                    Ok(_) => raw,
                    Err(failure) => {
                        let exception = match failure {
                            Failure::Unavailable(message) => message.to_owned(),
                            Failure::Error(error) => error.to_string(),
                        };
                        tracing::warn!(
                            recording_id = recording.id,
                            exception,
                            "DVR: pooled-provider URL resolution failed, using raw channel URL"
                        );
                        raw
                    }
                }
            }
            None => raw,
        }
    } else {
        recording.stream_url.clone()
    };
    let Some(stream_url) = stream_url.filter(|url| !strings::falsy(url)) else {
        return Err(laravel::Error::msg(format!(
            "Recording {} has no stream_url - cannot start",
            recording.id
        )));
    };
    let mut origins = network_guard::stream_origins(Some(recording.user_id)).await;
    // The proxy's own streams are its to serve, also one saved by an earlier start
    if let Some(origins) = &mut origins
        && (from_proxy || client::api_base_url().is_some_and(|base| network_guard::same_origin(&base, &stream_url)))
    {
        origins.push(stream_url.clone());
    }
    network_guard::check_stream_source(&stream_url, origins.as_deref())
        .await
        .map_err(laravel::Error::msg)?;
    if recording.stream_url.as_deref() != Some(stream_url.as_str()) {
        // `saveQuietly()`: no `updated` hook, but the timestamp still moves
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(Values::new().set("stream_url", stream_url.clone()).set(
                "updated_at",
                app_time::column(laravel::now().timestamp(), &settings.timezone()),
            ))
            .await?;
    }
    Ok((stream_url, origins))
}

/// The context `getChannelUrl()` sees in a queued job: no client, and the app URL as the
/// request's.
fn console_request(settings: &GeneralSettings) -> StreamRequest {
    let root_url = url::console_root();
    let environment = Environment::new(root_url.clone(), settings.clone());
    StreamRequest {
        input: Input::default(),
        ip: None,
        user_agent: None,
        scheme_and_host: root_url.clone(),
        root_url,
        base_url: environment.base_url,
        settings: settings.clone(),
        timezone: settings.timezone(),
        requested_channel_id: None,
        requested_episode_id: None,
    }
}

/// `M3uProxyService::startDvrBroadcast()`: the broadcast started under the recording's uuid,
/// recording from now (a late start or a resume) to the scheduled end, which already holds the
/// rule's padding. With transcoding on, the proxy deinterlaces and transcodes to H.264/AAC so
/// the segments play in a browser; otherwise it copies the source.
async fn start_broadcast(
    recording: &Recording,
    setting: &Setting,
    stream_url: &str,
    origins: Option<Vec<String>>,
    settings: &GeneralSettings,
) -> laravel::Result<String> {
    let network_id = recording.uuid.to_string();
    let duration = duration_seconds(
        laravel::now().timestamp(),
        recording.scheduled_start,
        recording.scheduled_end,
    );
    let base_url = Environment::new(url::console_root(), settings.clone()).base_url;
    let mut payload = json!({
        "stream_url": stream_url,
        "duration_seconds": duration,
        "dvr_mode": true,
        "hls_list_size": 0,
        "transcode": setting.transcode_recordings,
        "deinterlace": setting.transcode_recordings,
        // `config('proxy.broadcast_temp_dir')`, which the editor doesn't define
        "output_dir": null,
        "callback_url": streams::dvr_callback_url(settings, &base_url),
        "metadata": {
            "type": "dvr",
            "recording_id": network_id,
            "recording_db_id": recording.id.to_string(),
            "title": recording.title,
        },
    });
    // FFmpeg follows redirects and playlists on the proxy, which holds it to these
    if let Some(origins) = origins {
        payload["private_origins"] = json!(origins);
    }
    client::start_dvr_broadcast(&network_id, &payload)
        .await
        .map_err(laravel::Error::msg)?;
    Ok(network_id)
}

/// `(int) now()->max($start)->diffInSeconds($end, false)`, never negative: whole seconds
/// from now (or the start, when it's later) to the end.
fn duration_seconds(now: Timestamp, start: Timestamp, end: Timestamp) -> i64 {
    let from = now.max(start);
    let nanos = end.as_nanosecond() - from.as_nanosecond();
    i64::try_from(nanos / 1_000_000_000).unwrap_or(0).max(0)
}

/// `StartDvrRecording::handle()`'s failure: the recording failed, with its status hook, the
/// TV and the owner's bell told.
pub async fn failed_to_start(recording: &Recording, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    tracing::error!(
        "StartDvrRecording: recording {} failed to start - {message}",
        recording.id
    );
    Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("status", "failed")
                .set("error_message", message.to_owned())
                .set("updated_at", app_time::column(laravel::now().timestamp(), timezone)),
        )
        .await?;
    super::post_process::status_changed(recording, timezone).await?;
    let setting = Setting::find(recording.dvr_setting_id).await?;
    recording
        .notify_tv(setting.as_ref(), "Recording Failed", "danger", timezone)
        .await?;
    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::danger()
            .title("Recording Failed to Start")
            .body(recording.title.clone())
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_to_the_scheduled_end_from_now_or_the_start() {
        let at = |text: &str| text.parse::<Timestamp>().expect("a timestamp");
        let (start, end) = (at("2026-11-12T19:00:00Z"), at("2026-11-12T20:00:00Z"));
        assert_eq!(duration_seconds(at("2026-11-12T18:00:00Z"), start, end), 3600);
        assert_eq!(duration_seconds(at("2026-11-12T19:30:00.750Z"), start, end), 1799);
        assert_eq!(duration_seconds(at("2026-11-12T21:00:00Z"), start, end), 0);
    }
}
