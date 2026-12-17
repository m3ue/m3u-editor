//! `Channel::getEmbyStreamStats()`: a probe's first video and audio streams in the shape
//! Emby clients read.

use serde_json::{Map, Value, json};

use crate::support::{json, numbers};

/// The stats for the probed streams (at least one of them is present).
pub fn emby_shape(video: Option<&Value>, audio: Option<&Value>, format_bit_rate: Option<&Value>) -> Option<Value> {
    let mut result = Map::new();
    if let Some(video) = video {
        let get = |key: &str| video.get(key).filter(|value| !value.is_null());
        let width = get("width").filter(|value| json::truthy(value));
        let height = get("height").filter(|value| json::truthy(value));
        result.insert(
            "resolution".into(),
            match (width, height) {
                (Some(width), Some(height)) => json!(format!("{}x{}", json::to_string(width), json::to_string(height))),
                _ => Value::Null,
            },
        );
        result.insert("video_codec".into(), get("codec_name").cloned().unwrap_or(Value::Null));
        result.insert("video_profile".into(), get("profile").cloned().unwrap_or(Value::Null));
        result.insert(
            "video_level".into(),
            get("level").map_or(Value::Null, |level| json!(json::int(level))),
        );
        result.insert(
            "video_bit_depth".into(),
            json!(get("bits_per_raw_sample").map_or(8, json::int)),
        );
        result.insert(
            "video_ref_frames".into(),
            get("refs").map_or(Value::Null, |refs| json!(json::int(refs))),
        );
        result.insert("source_fps".into(), frame_rate(get("avg_frame_rate")));

        // MPEG-TS probes rarely give the video's own bit rate: the container's minus the audio's
        let mut bit_rate = get("bit_rate").map(json::float);
        if bit_rate.is_none()
            && let Some(format) = format_bit_rate
        {
            let audio_bps = audio
                .and_then(|audio| audio.get("bit_rate"))
                .filter(|rate| !rate.is_null())
                .map_or(0.0, json::float);
            let derived = json::float(format) - audio_bps;
            if derived > 0.0 {
                bit_rate = Some(derived);
            }
        }
        result.insert(
            "ffmpeg_output_bitrate".into(),
            match bit_rate.filter(|rate| *rate != 0.0) {
                Some(rate) => json!(numbers::round(rate / 1000.0, 1)),
                None => Value::Null,
            },
        );
    }
    if let Some(audio) = audio {
        let get = |key: &str| audio.get(key).filter(|value| !value.is_null());
        result.insert("audio_codec".into(), get("codec_name").cloned().unwrap_or(Value::Null));
        let channels = get("channels").filter(|value| json::truthy(value));
        result.insert(
            "audio_channels".into(),
            match channels {
                Some(channels) => json!(match json::int(channels) {
                    1 => "mono".to_owned(),
                    2 => "stereo".to_owned(),
                    6 => "5.1".to_owned(),
                    8 => "7.1".to_owned(),
                    _ => json::to_string(channels),
                }),
                None => get("channel_layout").cloned().unwrap_or(Value::Null),
            },
        );
        result.insert(
            "sample_rate".into(),
            get("sample_rate").map_or(Value::Null, |rate| json!(json::int(rate))),
        );
        result.insert(
            "audio_bitrate".into(),
            match get("bit_rate").filter(|rate| json::truthy(rate)) {
                Some(rate) => json!(numbers::round(json::float(rate) / 1000.0, 1)),
                None => Value::Null,
            },
        );
        result.insert(
            "audio_language".into(),
            get("tags")
                .and_then(|tags| tags.get("language"))
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    Some(Value::Object(result))
}

/// `avg_frame_rate` ("25/1", "30000/1001") as frames per second, to two places.
fn frame_rate(value: Option<&Value>) -> Value {
    let Some(value) = value.filter(|value| json::truthy(value)) else {
        return Value::Null;
    };
    let text = json::to_string(value);
    match text.split_once('/') {
        Some((numerator, denominator)) => {
            let denominator_value = numbers::float(denominator);
            if denominator_value > 0.0 {
                json!(numbers::round(numbers::float(numerator) / denominator_value, 2))
            } else {
                Value::Null
            }
        }
        None => json!(numbers::float(&text)),
    }
}
