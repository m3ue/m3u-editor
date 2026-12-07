//! The Stream Profiles list's actions (`App\Panel\StreamProfiles\...`).

use laravel::db::{self, Values};
use laravel::prelude::*;
use serde_json::json;

use super::Call;
use crate::http::response::php_json;
use crate::playlist::output::can_use_proxy;

/// A stock profile (`GenerateDefaultStreamProfiles::DEFAULTS`).
struct Stock {
    name: &'static str,
    description: &'static str,
    backend: &'static str,
    format: &'static str,
    args: &'static str,
}

/// `GenerateDefaultStreamProfiles::DEFAULTS`, in order.
const DEFAULTS: [Stock; 6] = [
    Stock {
        name: "Default Live Profile",
        description: "Optimized for live streaming content with CBR encoding.",
        backend: "ffmpeg",
        format: "ts",
        args: "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -f mpegts {output_args|pipe:1}",
    },
    Stock {
        name: "Default HLS Profile",
        description: "Optimized for live streaming with low latency, better buffering, and CBR encoding.",
        backend: "ffmpeg",
        format: "m3u8",
        args: "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -f hls {output_args|index.m3u8}",
    },
    Stock {
        name: "Default HLS fMP4 Profile",
        description: "HLS with fragmented MP4 (CMAF) segments - required for Apple AVKit on tvOS to play HEVC/H.265 streams.",
        backend: "ffmpeg",
        format: "m3u8",
        args: "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -hls_segment_type fmp4 -f hls {output_args|index.m3u8}",
    },
    Stock {
        name: "HDHomeRun / OTA Live",
        description: "For ATSC OTA broadcasts (HDHomeRun). Deinterlaces MPEG-2, encodes to H.264 High Profile Level 4.1 with superfast preset, and converts audio to AAC stereo.",
        backend: "ffmpeg",
        format: "ts",
        args: "-fflags +genpts -i {input_url} -max_muxing_queue_size 1024 -vf yadif=1:-1:0 -c:v libx264 -preset superfast -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|5000k} -fps_mode vfr -profile:v high -level 41 -c:a aac -b:a {audio_bitrate|128k} -ac 2 -f mpegts {output_args|pipe:1}",
    },
    Stock {
        name: "Default Streamlink Profile",
        description: "For platforms like Twitch and YouTube - extracts the stream directly without re-encoding.",
        backend: "streamlink",
        format: "ts",
        args: "best --hls-live-edge 3",
    },
    Stock {
        name: "Default yt-dlp Profile",
        description: "For platforms supported by yt-dlp - extracts the best available quality without re-encoding.",
        backend: "ytdlp",
        format: "ts",
        args: "bestvideo+bestaudio/best --no-playlist",
    },
];

/// `POST /internal/panel/stream-profiles/generate-defaults` (`GenerateDefaultStreamProfiles`):
/// the stock profiles, created for a user who can use the proxy.
pub(super) async fn generate_defaults(call: &Call<'_>) -> laravel::Result<Response> {
    if !can_use_proxy(&call.user) {
        return Err(laravel::abort_with(403, "This action is unauthorized."));
    }
    let now = call.fresh_timestamp();
    let mut created = Vec::new();
    for profile in &DEFAULTS {
        let id: i64 = db::table("stream_profiles")
            .insert_get_id(
                Values::new()
                    .set("user_id", call.user.id)
                    .set("name", profile.name)
                    .set("description", profile.description)
                    .set("backend", profile.backend)
                    .set("format", profile.format)
                    .set("args", profile.args)
                    .set("updated_at", now)
                    .set("created_at", now),
                "id",
            )
            .await?;
        created.push(id);
    }
    Ok(php_json(200, &json!({ "created": created })))
}
