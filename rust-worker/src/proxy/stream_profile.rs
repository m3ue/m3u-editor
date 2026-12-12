//! Transcoding profiles (`StreamProfile`) and `StreamProfileRuleEvaluator`, which resolves an
//! adaptive profile to a concrete one from the channel's probe data.

use laravel::model::model;
use serde_json::Value;

use crate::support::json as php;
use crate::support::numbers;

/// The editor's `stream_profiles` table.
#[model(table = "stream_profiles")]
pub struct StreamProfile {
    pub id: i64,
    pub user_id: i64,
    pub name: Option<String>,
    pub description: Option<String>,
    pub args: Option<String>,
    pub format: Option<String>,
    pub backend: Option<String>,
    pub cookies_path: Option<String>,
    pub rules: Option<Value>,
    pub else_stream_profile_id: Option<i64>,
    pub max_connections: Option<i16>,
}

impl StreamProfile {
    /// `isResolver()`: a Streamlink or yt-dlp backend.
    pub fn is_resolver(&self) -> bool {
        matches!(self.backend.as_deref(), Some("streamlink" | "ytdlp"))
    }

    /// `isAdaptive()`.
    pub fn is_adaptive(&self) -> bool {
        self.backend.as_deref() == Some("adaptive")
    }

    /// `$profile->format ?? 'ts'`.
    pub fn output_format(&self) -> String {
        self.format.clone().unwrap_or_else(|| "ts".into())
    }

    /// The user's profiles as select options (`StreamProfile::where('user_id', ...)->pluck('name', 'id')`).
    pub async fn choices(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
        Ok(Self::query()
            .filter(Self::user_id.eq(user_id))
            .order_by(Self::id.asc())
            .get()
            .await?
            .into_iter()
            .map(|profile| (profile.id.to_string(), profile.name.unwrap_or_default()))
            .collect())
    }

    pub async fn find_some(id: Option<i64>) -> laravel::Result<Option<Self>> {
        match id {
            Some(id) => Self::query().find(id).await,
            None => Ok(None),
        }
    }

    /// `StreamProfile::where('id', $id)->where('user_id', $userId)->first()`.
    pub async fn owned(id: i64, user_id: i64) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::id.eq(id) & Self::user_id.eq(user_id))
            .first()
            .await
    }
}

/// `StreamProfileRuleEvaluator::unwrap()`: non-adaptive profiles as they are, adaptive ones
/// resolved against the probe data (none when no rule matches and there's no fallback).
pub async fn unwrap(
    profile: Option<StreamProfile>,
    stream_stats: Option<&Value>,
) -> laravel::Result<Option<StreamProfile>> {
    let Some(profile) = profile else { return Ok(None) };
    if !profile.is_adaptive() {
        return Ok(Some(profile));
    }
    match resolve(profile.rules.as_ref(), profile.else_stream_profile_id, stream_stats).filter(|id| *id != 0) {
        Some(id) => StreamProfile::find_some(Some(id)).await,
        None => Ok(None),
    }
}

/// `resolve()`: the first matching rule's profile, else the fallback.
fn resolve(rules: Option<&Value>, fallback: Option<i64>, stream_stats: Option<&Value>) -> Option<i64> {
    let context = context(stream_stats);
    if let Some(Value::Array(rules)) = rules {
        for rule in rules {
            if rule_matches(rule, &context) {
                return rule.get("stream_profile_id").filter(|id| !id.is_null()).map(php::int);
            }
        }
    }
    fallback
}

type Context = Vec<(&'static str, Value)>;

fn get<'a>(context: &'a Context, field: &str) -> Option<&'a Value> {
    context
        .iter()
        .find(|(name, _)| *name == field)
        .map(|(_, value)| value)
        .filter(|value| !value.is_null())
}

/// `buildContext()`: the first video and audio streams and the format, flattened.
fn context(stream_stats: Option<&Value>) -> Context {
    let mut context: Context = Vec::new();
    let (mut video, mut audio, mut format) = (false, false, false);
    let entries: Vec<&Value> = match stream_stats {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    };
    let field = |object: &Value, key: &str| object.get(key).cloned().unwrap_or(Value::Null);
    for entry in entries {
        if !entry.is_object() {
            continue;
        }
        let stream = entry.get("stream").filter(|stream| !stream.is_null());
        let codec_type = stream
            .and_then(|stream| stream.get("codec_type"))
            .and_then(Value::as_str);
        if !video && let Some(stream) = stream.filter(|_| codec_type == Some("video")) {
            context.push(("video.codec_name", field(stream, "codec_name")));
            context.push(("video.profile", field(stream, "profile")));
            context.push(("video.height", numeric(stream.get("height"))));
            context.push(("video.width", numeric(stream.get("width"))));
            context.push(("video.bit_rate", numeric(stream.get("bit_rate"))));
            context.push(("video.frame_rate", frame_rate(stream.get("avg_frame_rate"))));
            context.push(("video.display_aspect_ratio", field(stream, "display_aspect_ratio")));
            video = true;
            continue;
        }
        if !audio && let Some(stream) = stream.filter(|_| codec_type == Some("audio")) {
            context.push(("audio.codec_name", field(stream, "codec_name")));
            context.push(("audio.channels", numeric(stream.get("channels"))));
            context.push(("audio.sample_rate", numeric(stream.get("sample_rate"))));
            audio = true;
            continue;
        }
        if !format && let Some(format_object) = entry.get("format").filter(|format| !format.is_null()) {
            context.push(("format.format_name", field(format_object, "format_name")));
            format = true;
        }
    }
    context
}

/// `numeric()`: ints and floats as they are, numeric strings as floats, else null.
fn numeric(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(number)) => Value::Number(number.clone()),
        Some(Value::String(text)) if !text.is_empty() => numbers::numeric(text)
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        _ => Value::Null,
    }
}

/// `parseFrameRate()`: `num/den` as a float, `0/0` (unknown) as null.
fn frame_rate(value: Option<&Value>) -> Value {
    let Some(Value::String(text)) = value else {
        return Value::Null;
    };
    if text.is_empty() {
        return Value::Null;
    }
    let rate = match text.split_once('/') {
        None => numbers::numeric(text),
        Some((num, den)) => match (numbers::numeric(num), numbers::numeric(den)) {
            (Some(num), Some(den)) if den != 0.0 => Some(num / den),
            _ => None,
        },
    };
    rate.and_then(serde_json::Number::from_f64)
        .map_or(Value::Null, Value::Number)
}

fn rule_matches(rule: &Value, context: &Context) -> bool {
    let conditions: Vec<&Value> = match rule.get("conditions") {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    };
    !conditions.is_empty() && conditions.iter().all(|condition| condition_matches(condition, context))
}

fn condition_matches(condition: &Value, context: &Context) -> bool {
    let (Some(field), Some(op)) = (
        condition.get("field").filter(|field| !field.is_null()),
        condition.get("op").filter(|op| !op.is_null()),
    ) else {
        return false;
    };
    let Some(actual) = get(context, &php::to_string(field)) else {
        return false;
    };
    let expected = condition.get("value").cloned().unwrap_or(Value::Null);
    let lowered = |value: &Value| match value {
        Value::String(text) => Value::String(text.to_lowercase()),
        other => other.clone(),
    };
    let list = |expected: &Value| -> Vec<Value> {
        let items: Vec<Value> = match expected {
            Value::Array(items) => items.clone(),
            Value::Object(map) => map.values().cloned().collect(),
            Value::Null => Vec::new(),
            other => vec![other.clone()],
        };
        if actual.is_string() {
            items
                .iter()
                .map(|item| Value::String(php::to_string(item).to_lowercase()))
                .collect()
        } else {
            items
        }
    };
    let compare = |pick: fn(f64, f64) -> bool| {
        php::is_numeric(actual) && php::is_numeric(&expected) && pick(php::float(actual), php::float(&expected))
    };
    match php::to_string(op).as_str() {
        "=" => scalar_equals(actual, &expected),
        "!=" => !scalar_equals(actual, &expected),
        ">" => compare(|a, b| a > b),
        ">=" => compare(|a, b| a >= b),
        "<" => compare(|a, b| a < b),
        "<=" => compare(|a, b| a <= b),
        "in" => list(&expected).iter().any(|item| php::loose_eq(&lowered(actual), item)),
        "not_in" => !list(&expected).iter().any(|item| php::loose_eq(&lowered(actual), item)),
        _ => false,
    }
}

/// `scalarEquals()`: numbers by value, strings case-insensitively, else loosely.
fn scalar_equals(actual: &Value, expected: &Value) -> bool {
    if php::is_numeric(actual) && php::is_numeric(expected) {
        return php::float(actual) == php::float(expected);
    }
    if let (Value::String(a), Value::String(b)) = (actual, expected) {
        return a.eq_ignore_ascii_case(b);
    }
    php::loose_eq(actual, expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_rules_against_probe_data() {
        let stats = json!([
            {"stream": {"codec_type": "video", "codec_name": "HEVC", "height": 2160, "avg_frame_rate": "50/1"}},
            {"stream": {"codec_type": "audio", "codec_name": "ac3", "channels": 6}},
            {"format": {"format_name": "mpegts"}}
        ]);
        let rules = json!([
            {"conditions": [{"field": "video.height", "op": ">=", "value": "2160"}, {"field": "video.codec_name", "op": "in", "value": ["h264", "hevc"]}], "stream_profile_id": "7"},
            {"conditions": [], "stream_profile_id": 9}
        ]);
        assert_eq!(resolve(Some(&rules), Some(3), Some(&stats)), Some(7));
        let rules =
            json!([{"conditions": [{"field": "video.frame_rate", "op": "<", "value": 30}], "stream_profile_id": 4}]);
        assert_eq!(resolve(Some(&rules), Some(3), Some(&stats)), Some(3));
        assert_eq!(resolve(Some(&rules), Some(3), None), Some(3));
    }
}
