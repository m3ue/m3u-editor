//! The token API's proxy routes (`ProxyController::status()` and `streams()`), registered
//! while the proxy integration is enabled. The streams are the m3u-proxy's, kept to the
//! caller's playlists as `M3uProxyService::fetchActiveStreams()` keeps them; a proxy answer
//! PHP would throw on (a missing field, text it can't parse) is the editor's.

use std::collections::{HashMap, HashSet};

use laravel::db::sqlx::Row as _;
use laravel::prelude::*;
use laravel::time::{Timestamp, ZonedDateTime};
use serde_json::{Map, Value, json};

use super::super::response::php_json;
use super::writes::{answer, refuse};
use super::{Call, Refused};
use crate::media::logos::Logos;
use crate::models::{Channel, Episode};
use crate::playlist::output::channels::Sql;
use crate::playlist::output::m3u::Environment;
use crate::proxy::client::{self, Listing};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::carbon;
use crate::support::json as php;
use crate::support::{numbers, strings};

/// `ProxyController::status()`.
pub(super) async fn status(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, status_response(call).await)
}

async fn status_response(call: &Call<'_>) -> Result<Response, Refused> {
    let editor = crate::config::editor();
    let proxy_enabled = editor.external_proxy_enabled();
    let public_url = editor.m3u_proxy_public_url.clone().filter(|url| !strings::falsy(url));
    let playlists = user_playlists(call.user_id).await?;
    // A failed fetch counts no streams
    let streams = match client::listing("/streams", "streams").await {
        Listing::Body(body) => owned_streams(&body, &playlists)?,
        Listing::Failed(_) => Vec::new(),
    };

    // Grouped by playlist, in the order the streams name them
    let mut by_playlist: Vec<(String, i64)> = Vec::new();
    for stream in &streams {
        let Some(uuid) = metadata(stream, "playlist_uuid").and_then(Value::as_str) else {
            continue;
        };
        match by_playlist.iter_mut().find(|(seen, _)| seen == uuid) {
            Some((_, count)) => *count += 1,
            None => by_playlist.push((uuid.to_owned(), 1)),
        }
    }
    let by_playlist: Vec<Value> = by_playlist
        .into_iter()
        .map(|(uuid, count)| {
            let name = playlists
                .get(&uuid)
                .cloned()
                .flatten()
                .unwrap_or_else(|| "Unknown".into());
            json!({ "playlist_uuid": uuid, "playlist_name": name, "active_count": count })
        })
        .collect();

    let (proxy_info, health) = if !proxy_enabled {
        (Value::Null, "disabled")
    } else {
        match client::proxy_info().await {
            Some(info) => (info, "healthy"),
            None => (Value::Null, "unhealthy"),
        }
    };

    Ok(php_json(
        200,
        &json!({
            "proxy_enabled": proxy_enabled,
            "mode": if proxy_enabled { "external" } else { "embedded" },
            "proxy_url": public_url.map_or_else(|| editor.m3u_proxy_host_config(), Value::from),
            "using_failover_resolver": crate::proxy::streams::using_resolver(&call.settings),
            "active_streams": streams.len(),
            "streams_by_playlist": by_playlist,
            "proxy_info": proxy_info,
            "health": health,
        }),
    ))
}

/// `ProxyController::streams()`.
pub(super) async fn streams(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, streams_response(call).await)
}

async fn streams_response(call: &Call<'_>) -> Result<Response, Refused> {
    let playlists = user_playlists(call.user_id).await?;
    // Both lists are fetched before either's failure is reported
    let streams = client::listing("/streams", "streams").await;
    let clients = client::listing("/clients", "clients").await;
    let streams = match streams {
        Listing::Body(body) => owned_streams(&body, &playlists)?,
        Listing::Failed(error) => return Ok(failed(&error)),
    };
    let clients = match clients {
        Listing::Body(body) => listed(&body, "clients")?,
        Listing::Failed(error) => return Ok(failed(&error)),
    };

    if streams.is_empty() {
        return Ok(php_json(
            200,
            &json!({
                "success": true,
                "streams": [],
                "globalStats": {
                    "total_streams": 0,
                    "active_streams": 0,
                    "total_clients": 0,
                    "total_bandwidth_kbps": 0,
                    "avg_clients_per_stream": "0.00",
                },
                "systemStats": [],
            }),
        ));
    }

    // `collect($clients)->groupBy('stream_id')`
    let mut clients_by_stream: HashMap<String, Vec<&Value>> = HashMap::new();
    for client in &clients {
        let key = match client.get("stream_id") {
            None | Some(Value::Null) => String::new(),
            Some(value @ (Value::String(_) | Value::Bool(_))) => php::to_string(value),
            Some(value) if value.is_i64() => php::to_string(value),
            Some(_) => return refuse(),
        };
        clients_by_stream.entry(key).or_default().push(client);
    }

    let environment = Environment::new(super::super::root_url(call.request), call.settings.clone());
    let logos = Logos {
        environment: &environment,
    };
    let mut rows = Vec::new();
    for stream in &streams {
        rows.push(stream_row(stream, &clients_by_stream, &logos, call.now).await?);
    }

    let mut total_clients = Total::default();
    let mut total_bandwidth = 0.0;
    let mut active = 0;
    for row in &rows {
        total_clients.add(&row["client_count"]);
        total_bandwidth += php::float(&row["bandwidth_kbps"]);
        if row["status"] == "active" {
            active += 1;
        }
    }
    let average = numbers::number_format(total_clients.as_f64() / rows.len() as f64, 2);

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "streams": rows,
            "globalStats": {
                "total_streams": rows.len(),
                "active_streams": active,
                "total_clients": total_clients.value(),
                "total_bandwidth_kbps": numbers::round(total_bandwidth, 2),
                "avg_clients_per_stream": average,
            },
            "systemStats": [],
        }),
    ))
}

fn failed(error: &str) -> Response {
    php_json(500, &json!({ "success": false, "error": error }))
}

/// `array_sum()` of the streams' client counts: an int unless a count is a float.
#[derive(Default)]
struct Total {
    int: i64,
    float: Option<f64>,
}

impl Total {
    fn add(&mut self, value: &Value) {
        match (value.as_i64(), &mut self.float) {
            (Some(int), None) => self.int += int,
            _ => *self.float.get_or_insert(self.int as f64) += php::float(value),
        }
    }

    fn as_f64(&self) -> f64 {
        self.float.unwrap_or(self.int as f64)
    }

    fn value(&self) -> Value {
        self.float.map_or(Value::from(self.int), Value::from)
    }
}

/// One stream of `streams()`.
async fn stream_row(
    stream: &Value,
    clients_by_stream: &HashMap<String, Vec<&Value>>,
    logos: &Logos<'_>,
    now: Timestamp,
) -> Result<Value, Refused> {
    let stream_id = field(stream, "stream_id")?;
    if !(stream_id.is_string() || stream_id.is_i64()) {
        return refuse();
    }
    let stream_clients = clients_by_stream
        .get(&php::to_string(stream_id))
        .map(Vec::as_slice)
        .unwrap_or_default();

    let model = model(stream, logos).await?;

    let started = time(field(stream, "created_at")?)?;
    let uptime = carbon::diff_for_humans(started.timestamp(), now);
    let bytes = whole(field(stream, "total_bytes_served")?)?;
    let duration = carbon::diff_in_seconds(started.timestamp(), now);
    let bandwidth = if duration > 0.0 {
        json!(numbers::round((bytes as f64 * 8.0) / duration / 1000.0, 2))
    } else {
        json!(0)
    };

    let mut clients = Vec::new();
    for client in stream_clients {
        let connected = time(field(client, "created_at")?)?;
        let last_access = time(field(client, "last_access")?)?;
        let is_active = client.get("is_connected").is_some_and(php::truthy)
            || carbon::diff_in_seconds(last_access.timestamp(), now) < 30.0;
        clients.push(json!({
            "ip": field(client, "ip_address")?,
            "username": client.get("username").cloned().unwrap_or(Value::Null),
            "connected_at": wall_clock(&connected),
            "duration": carbon::diff_for_humans(connected.timestamp(), now),
            "bytes_received": format_bytes(whole(field(client, "bytes_served")?)?),
            "bandwidth": "N/A",
            "is_active": is_active,
        }));
    }

    let transcoding = metadata(stream, "transcoding").cloned().unwrap_or(Value::Bool(false));
    let mut transcoding_format = Value::Null;
    if php::truthy(&transcoding) {
        let profile = match metadata(stream, "profile_id") {
            None => None,
            Some(id) => StreamProfile::query().find(key(id)?).await?,
        };
        if let Some(profile) = profile {
            transcoding_format = Value::from(match profile.format.as_deref() {
                Some("m3u8") => "HLS".to_owned(),
                format => format.unwrap_or_default().to_ascii_uppercase(),
            });
        }
    }

    let Some(stream_type) = field(stream, "stream_type")?.as_str() else {
        return refuse();
    };
    let client_count = field(stream, "client_count")?;
    if !client_count.is_number() {
        return refuse();
    }
    let playing = php::truthy(field(stream, "is_active")?) && php::float(client_count) > 0.0;
    let failover_index = number_or_zero(stream.get("current_failover_index"))?;
    let failover_attempts = number_or_zero(stream.get("failover_attempts"))?;
    let last_failover_time = match stream.get("last_failover_time") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => Value::from(wall_clock(&time(value)?)),
    };

    Ok(json!({
        "stream_id": stream_id,
        "source_url": truncate_url(field(stream, "original_url")?)?,
        "current_url": field(stream, "current_url")?,
        "format": stream_type.to_ascii_uppercase(),
        "status": if playing { "active" } else { "idle" },
        "client_count": client_count,
        "bandwidth_kbps": bandwidth,
        "bytes_transferred": format_bytes(bytes),
        "uptime": uptime,
        "started_at": wall_clock(&started),
        "process_running": playing,
        "model": model,
        "clients": clients,
        "has_failover": field(stream, "has_failover")?,
        "error_count": field(stream, "error_count")?,
        "segments_served": field(stream, "total_segments_served")?,
        "transcoding": transcoding,
        "transcoding_format": transcoding_format,
        "failover_urls": or(stream.get("failover_urls"), json!([])),
        "failover_resolver_url": or(stream.get("failover_resolver_url"), Value::Null),
        "current_failover_index": or(stream.get("current_failover_index"), json!(0)),
        "failover_attempts": or(stream.get("failover_attempts"), json!(0)),
        "last_failover_time": last_failover_time,
        "using_failover": failover_index > 0.0 || failover_attempts > 0.0,
    }))
}

/// The stream's `model`: the channel or episode its metadata names.
async fn model(stream: &Value, logos: &Logos<'_>) -> Result<Value, Refused> {
    let (Some(kind), Some(id)) = (metadata(stream, "type"), metadata(stream, "id")) else {
        return Ok(json!([]));
    };
    let mut model = Map::new();
    model.insert("type".into(), kind.clone());
    model.insert("id".into(), id.clone());
    let mut title = None;
    let mut logo = None;
    match kind.as_str() {
        Some("channel") => {
            let id = key(id)?;
            model.insert("channel_number".into(), Value::Null);
            model.insert(
                "playlist_uuid".into(),
                metadata(stream, "playlist_uuid").cloned().unwrap_or(Value::Null),
            );
            let channel = Channel::query()
                .filter(Channel::id.eq(id) & Channel::is_aio_failover_clone.eq(false))
                .first()
                .await?;
            if let Some(channel) = channel {
                // The `channel` number and the playlist's uuid, which the model doesn't hold
                let mut sql = Sql::default();
                sql.push("select \"channel\", (select \"uuid\"::text from \"playlists\" where \"playlists\".\"id\" = \"channels\".\"playlist_id\") as \"uuid\" from \"channels\" where \"id\" = ")
                    .int(channel.id);
                if let Some(row) = sql.fetch_all().await?.first() {
                    let number: Option<i32> = row.try_get("channel")?;
                    model.insert("channel_number".into(), number.map_or(Value::Null, Value::from));
                    if let Some(uuid) = row.try_get::<Option<String>, _>("uuid")? {
                        model.insert("playlist_uuid".into(), Value::from(uuid));
                    }
                }
                title = channel
                    .name_custom
                    .clone()
                    .or_else(|| channel.name.clone())
                    .or_else(|| channel.title.clone());
                logo = Some(logos.channel_logo_url(&channel).await?);
            }
        }
        Some("episode") => {
            let episode = Episode::query()
                .filter(Episode::id.eq(key(id)?) & Episode::is_aio_failover_clone.eq(false))
                .first()
                .await?;
            if let Some(episode) = episode {
                title = episode.title.clone();
                logo = Some(logos.episode_logo_url(&episode).await?);
            }
        }
        _ => {}
    }
    let truthy = |text: &Option<String>| text.as_deref().is_some_and(|text| !strings::falsy(text));
    if truthy(&title) || truthy(&logo) {
        model.insert("title".into(), Value::from(title.unwrap_or_else(|| "N/A".into())));
        model.insert("logo".into(), logo.map_or(Value::Null, Value::from));
    }
    Ok(Value::Object(model))
}

/// The user's playlists of every kind (`getAllPlaylistUuids()`), uuid to name.
async fn user_playlists(user_id: i64) -> laravel::Result<HashMap<String, Option<String>>> {
    let mut sql = Sql::default();
    for (index, table) in ["playlists", "custom_playlists", "merged_playlists", "playlist_aliases"]
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            sql.push(" union all ");
        }
        // A text uuid, whatever the column's type
        sql.push(&format!(
            "select \"uuid\"::text as \"uuid\", \"name\" from \"{table}\" where \"user_id\" = "
        ))
        .int(user_id);
    }
    let mut playlists = HashMap::new();
    for row in sql.fetch_all().await? {
        let uuid: Option<String> = row.try_get("uuid")?;
        if let Some(uuid) = uuid {
            playlists
                .entry(uuid)
                .or_insert(row.try_get::<Option<String>, _>("name")?);
        }
    }
    Ok(playlists)
}

/// The listing's `$data[$key] ?? []` items, refused when PHP couldn't iterate them.
fn listed(body: &Value, key: &str) -> Result<Vec<Value>, Refused> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(Value::Object(items)) => Ok(items.values().cloned().collect()),
        Some(_) => refuse(),
    }
}

/// `fetchActiveStreams()`' filter: the streams on one of the user's playlists.
fn owned_streams(body: &Value, playlists: &HashMap<String, Option<String>>) -> Result<Vec<Value>, Refused> {
    let uuids: HashSet<&str> = playlists.keys().map(String::as_str).collect();
    let mut owned = Vec::new();
    for stream in listed(body, "streams")? {
        match metadata(&stream, "playlist_uuid") {
            None => {}
            Some(Value::String(uuid)) if uuids.contains(uuid.as_str()) => owned.push(stream),
            Some(Value::String(_)) => {}
            // `in_array()`'s loose comparison of another type
            Some(_) => return refuse(),
        }
    }
    Ok(owned)
}

/// `isset($stream['metadata'][$key])`: the value, when the metadata is an array holding it.
fn metadata<'a>(stream: &'a Value, key: &str) -> Option<&'a Value> {
    stream
        .get("metadata")
        .filter(|metadata| metadata.is_object())
        .and_then(|metadata| metadata.get(key))
        .filter(|value| !value.is_null())
}

/// `$item[$key]`, which PHP warns (and the app throws) on when missing.
fn field<'a>(item: &'a Value, key: &str) -> Result<&'a Value, Refused> {
    match item.as_object().and_then(|item| item.get(key)) {
        Some(value) => Ok(value),
        None => refuse(),
    }
}

/// `$value ?? $default`.
fn or(value: Option<&Value>, default: Value) -> Value {
    value.filter(|value| !value.is_null()).cloned().unwrap_or(default)
}

/// `($value ?? 0)` compared with a number.
fn number_or_zero(value: Option<&Value>) -> Result<f64, Refused> {
    match value {
        None | Some(Value::Null) => Ok(0.0),
        Some(value) if value.is_number() => Ok(php::float(value)),
        Some(_) => refuse(),
    }
}

/// A model id `find()` binds: an int, or digits.
fn key(value: &Value) -> Result<i64, Refused> {
    let parsed = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse().ok())
                .flatten()
        }
        _ => None,
    };
    parsed.ok_or(Refused::Editor)
}

/// An `int` parameter's value.
fn whole(value: &Value) -> Result<i64, Refused> {
    value.as_i64().ok_or(Refused::Editor)
}

/// `Carbon::parse($value, 'UTC')` of the proxy's timestamps.
fn time(value: &Value) -> Result<ZonedDateTime, Refused> {
    value.as_str().and_then(carbon::parse_iso).ok_or(Refused::Editor)
}

/// `->format('Y-m-d H:i:s')`, in the parsed offset.
fn wall_clock(at: &ZonedDateTime) -> String {
    at.strftime("%Y-%m-%d %H:%M:%S").to_string()
}

/// `truncateUrl()`: over 50 bytes, the first 47 and `...` (a cut through a character would
/// fail the JSON encoding).
fn truncate_url(value: &Value) -> Result<String, Refused> {
    let Some(url) = value.as_str() else {
        return refuse();
    };
    if url.len() <= 50 {
        return Ok(url.to_owned());
    }
    if !url.is_char_boundary(47) {
        return refuse();
    }
    Ok(format!("{}...", &url[..47]))
}

/// `formatBytes()`.
fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value > 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{} {}", numbers::float_to_string(numbers::round(value, 2)), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{format_bytes, truncate_url};

    #[test]
    fn formats_bytes_like_the_controller() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1024), "1024 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5 MB");
        assert_eq!(format_bytes(1_234_567_890), "1.15 GB");
    }

    #[test]
    fn truncates_long_urls() {
        let long = format!("http://example.test/{}", "a".repeat(40));
        assert_eq!(truncate_url(&json!(long)).ok(), Some(format!("{}...", &long[..47])));
        assert_eq!(
            truncate_url(&json!("http://short.test")).ok().as_deref(),
            Some("http://short.test")
        );
        assert!(truncate_url(&json!(format!("{}é", "a".repeat(46)) + &"b".repeat(10))).is_err());
        assert!(truncate_url(&json!(null)).is_err());
    }
}
