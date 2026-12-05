//! `Model::toArray()` of a whole row, for responses that send a model as Eloquent serializes
//! it: every column in table order, the model's casts and accessors applied, and dates as
//! UTC ISO 8601 strings with microseconds.

use laravel::db::sqlx::Row;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::playlist::output::channels::Sql;
use crate::support::{json as php, numbers};

/// A model attribute cast.
#[derive(Debug, Clone, Copy)]
pub enum Cast {
    Integer,
    Boolean,
    Float,
    String,
    Array,
    DateTime,
    /// `decimal:<places>`.
    Decimal(usize),
}

/// An accessor over a model's own attribute: its replacement value, or `None` for an
/// attribute it doesn't access.
pub type Accessor = fn(&str, &Value, &TimeZone) -> Option<Value>;

/// What serializing a model's row needs to know.
pub struct Shape {
    pub table: &'static str,
    pub casts: &'static [(&'static str, Cast)],
    /// The `ExcludeAioFailoverClonesScope` global scope.
    pub excludes_clones: bool,
    /// The model's accessors over its own attributes (`get<Name>Attribute()`), which
    /// replace the cast value.
    pub accessor: Option<Accessor>,
}

/// `Model::find($id)?->toArray()`.
pub async fn find(shape: &Shape, id: i64, timezone: &TimeZone) -> laravel::Result<Option<Map<String, Value>>> {
    // `row_to_json()` reads every column in table order with its type, which the query
    // builder can't select generically
    let mut sql = Sql::default();
    sql.push(&format!(
        "select row_to_json(t)::text as row from \"{}\" t where t.\"id\" = ",
        shape.table
    ))
    .int(id);
    if shape.excludes_clones {
        sql.push(" and t.\"is_aio_failover_clone\" = ").bool(false);
    }
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text: String = row.try_get("row")?;
    let Ok(Value::Object(columns)) = serde_json::from_str::<Value>(&text) else {
        return Ok(None);
    };
    Ok(Some(to_array(shape, columns, timezone)))
}

/// The cast attributes of a row read with `row_to_json()`.
pub fn to_array(shape: &Shape, columns: Map<String, Value>, timezone: &TimeZone) -> Map<String, Value> {
    let mut array = Map::new();
    for (key, value) in columns {
        let accessed = shape.accessor.and_then(|accessor| accessor(&key, &value, timezone));
        let cast = shape
            .casts
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, cast)| *cast)
            .or_else(|| matches!(key.as_str(), "created_at" | "updated_at").then_some(Cast::DateTime));
        let value = match (accessed, cast) {
            (Some(accessed), _) => accessed,
            (None, Some(cast)) => apply(cast, value, timezone),
            (None, None) => value,
        };
        array.insert(key, value);
    }
    array
}

fn apply(cast: Cast, value: Value, timezone: &TimeZone) -> Value {
    if value.is_null() {
        return value;
    }
    match cast {
        Cast::Integer => json!(php::int(&value)),
        Cast::Boolean => json!(php::truthy(&value)),
        Cast::Float => json!(php::float(&value)),
        Cast::String => json!(php::to_string(&value)),
        Cast::Array => decoded(value),
        Cast::DateTime => match &value {
            Value::String(text) => serialize_local(text, timezone).map_or(Value::Null, Value::String),
            _ => value,
        },
        Cast::Decimal(places) => json!(format!("{:.places$}", php::float(&value))),
    }
}

/// An `array` cast: `json_decode($value, true)`, where an empty object is an empty array.
fn decoded(value: Value) -> Value {
    let value = match value {
        Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
        other => other,
    };
    match value {
        Value::Object(map) if map.is_empty() => Value::Array(Vec::new()),
        other => other,
    }
}

/// A stored wall-clock time (`2026-12-01T14:23:45` as `row_to_json()` writes it, or
/// `2026-12-01 14:23:45`) as `serializeDate()` sends it.
pub fn serialize_local(text: &str, timezone: &TimeZone) -> Option<String> {
    let local: DateTime = text.trim().replace(' ', "T").parse().ok()?;
    let zoned = local.to_zoned_datetime(timezone.clone()).ok()?;
    Some(zoned.timestamp().strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string())
}

/// `App\Models\Channel`.
pub const CHANNEL: Shape = Shape {
    table: "channels",
    casts: &[
        ("id", Cast::Integer),
        ("channel", Cast::Integer),
        ("channel_minor", Cast::Integer),
        ("shift", Cast::Integer),
        ("enabled", Cast::Boolean),
        ("user_id", Cast::Integer),
        ("playlist_id", Cast::Integer),
        ("network_id", Cast::Integer),
        ("group_id", Cast::Integer),
        ("stream_profile_id", Cast::Integer),
        ("catchup_channel_id", Cast::Integer),
        ("extvlcopt", Cast::Array),
        ("kodidrop", Cast::Array),
        ("is_custom", Cast::Boolean),
        ("is_vod", Cast::Boolean),
        ("enable_proxy", Cast::Boolean),
        ("proxy_options", Cast::Array),
        ("tmdb_id", Cast::Integer),
        ("tvdb_id", Cast::Integer),
        ("imdb_id", Cast::String),
        ("info", Cast::Array),
        ("movie_data", Cast::Array),
        ("sync_settings", Cast::Array),
        ("last_metadata_fetch", Cast::DateTime),
        ("source_added_at", Cast::DateTime),
        ("aed_profile_id", Cast::Integer),
        ("epg_map_enabled", Cast::Boolean),
        ("sort", Cast::Decimal(4)),
        ("stream_stats", Cast::Array),
        ("stream_stats_probed_at", Cast::DateTime),
        ("probe_enabled", Cast::Boolean),
        ("last_scrubbed_at", Cast::DateTime),
        ("last_scrubber_live", Cast::Boolean),
        ("year", Cast::Integer),
        ("edition", Cast::String),
        ("aio_integration_id", Cast::Integer),
        ("aio_last_resolved_at", Cast::DateTime),
        ("is_aio_failover_clone", Cast::Boolean),
    ],
    excludes_clones: true,
    accessor: Some(channel_accessor),
};

/// `Channel::getStreamStatsAttribute()`: the decoded stats, or an empty list.
fn channel_accessor(key: &str, value: &Value, _timezone: &TimeZone) -> Option<Value> {
    if key != "stream_stats" {
        return None;
    }
    let decoded = match value {
        Value::Null => Value::Null,
        other => decoded(other.clone()),
    };
    Some(if php::truthy(&decoded) { decoded } else { json!([]) })
}

/// `App\Models\Episode`.
pub const EPISODE: Shape = Shape {
    table: "episodes",
    casts: &[
        ("id", Cast::Integer),
        ("new", Cast::Boolean),
        ("enabled", Cast::Boolean),
        ("source_episode_id", Cast::Integer),
        ("user_id", Cast::Integer),
        ("playlist_id", Cast::Integer),
        ("series_id", Cast::Integer),
        ("season_id", Cast::Integer),
        ("episode_num", Cast::Integer),
        ("season", Cast::Integer),
        ("tmdb_id", Cast::Integer),
        ("info", Cast::Array),
        ("stream_stats", Cast::Array),
        ("stream_stats_probed_at", Cast::DateTime),
        ("stream_stats_inferred_from_id", Cast::Integer),
        ("probe_enabled", Cast::Boolean),
        ("is_custom", Cast::Boolean),
        ("aio_last_resolved_at", Cast::DateTime),
        ("aio_air_date", Cast::DateTime),
        ("is_aio_failover_clone", Cast::Boolean),
    ],
    excludes_clones: true,
    accessor: Some(episode_accessor),
};

/// `Episode::getAddedAttribute()`: a numeric value is a Unix time, anything else a date
/// (`null` when blank or unreadable), serialized as a date.
fn episode_accessor(key: &str, value: &Value, timezone: &TimeZone) -> Option<Value> {
    if key != "added" {
        return None;
    }
    let text = match value {
        Value::Null => return Some(Value::Null),
        other => php::to_string(other),
    };
    if !php::truthy(&json!(text)) {
        return Some(Value::Null);
    }
    if let Some(seconds) = numbers::numeric(&text) {
        let at = laravel::time::Timestamp::from_second(seconds as i64).ok()?;
        return Some(json!(at.strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string()));
    }
    let text = text.trim();
    if let Ok(at) = text.parse::<laravel::time::Timestamp>() {
        return Some(json!(at.strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string()));
    }
    Some(serialize_local(text, timezone).map_or(Value::Null, Value::String))
}
