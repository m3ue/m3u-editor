//! Reading an EPG's programme cache as `EpgCacheService` does for the playlist EPG output:
//! which cache directory is active, whether the cache is still valid, and the programmes of
//! its SQLite store (`EpgProgrammeStore`).

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

/// `EpgCacheService::CACHE_VERSION`, then `PREVIOUS_CACHE_VERSIONS`.
const CACHE_VERSIONS: [&str; 2] = ["v2", "v1"];
const METADATA_FILE: &str = "metadata.json";
const PROGRAMMES_DB_FILE: &str = "programmes.sqlite";

/// The EPG columns the cache checks read.
#[derive(Debug, Clone)]
pub struct CachedEpg {
    pub uuid: Option<String>,
    pub processing_phase: Option<String>,
    pub status: Option<String>,
}

/// `getActiveCacheDir()`: the current version's directory when it has metadata, else the
/// first legacy one that does, else the current one.
pub fn active_dir(disk: &Path, uuid: &str) -> PathBuf {
    let directory = |version: &str| disk.join("epg-cache").join(uuid).join(version);
    CACHE_VERSIONS
        .iter()
        .map(|version| directory(version))
        .find(|candidate| candidate.join(METADATA_FILE).exists())
        .unwrap_or_else(|| directory(CACHE_VERSIONS[0]))
}

/// `getProgrammeStorePath()`: the current version's programme store, when that's the active cache.
pub fn programmes_path(disk: &Path, uuid: &str) -> Option<PathBuf> {
    let directory = active_dir(disk, uuid);
    let path = directory.join(PROGRAMMES_DB_FILE);
    (directory.ends_with(CACHE_VERSIONS[0]) && path.is_file()).then_some(path)
}

/// `getCacheMetadata()`: the active cache's metadata, `None` when it has none (or it isn't
/// JSON, which PHP's `json_decode()` reads as `null`).
pub fn metadata(disk: &Path, uuid: &str) -> Option<Value> {
    let text = std::fs::read_to_string(active_dir(disk, uuid).join(METADATA_FILE)).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(|value| !value.is_null())
}

/// `isCacheValid()`: not mid-rebuild, with metadata, and built after the source file last
/// changed (a missing source file leaves the cache valid).
pub fn is_valid(disk: &Path, epg: &CachedEpg) -> bool {
    if epg.processing_phase.as_deref() == Some("cache") || epg.status.as_deref() == Some("processing") {
        return false;
    }
    let directory = active_dir(disk, epg.uuid.as_deref().unwrap_or_default());
    let Ok(metadata) = std::fs::read_to_string(directory.join(METADATA_FILE)) else {
        return false;
    };
    // An unreadable payload reads as `null`, whose `cache_created` is 0
    let created = serde_json::from_str::<Value>(&metadata)
        .ok()
        .and_then(|metadata| metadata.get("cache_created").cloned())
        .map_or(0.0, |created| crate::support::json::float(&created));

    // The source XMLTV file (`Epg::getFilePathAttribute()`)
    let source = disk
        .join("epg")
        .join(epg.uuid.as_deref().unwrap_or_default())
        .join("epg.xml");
    match std::fs::metadata(&source).and_then(|metadata| metadata.modified()) {
        Ok(modified) => {
            let modified = modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            modified as f64 <= created
        }
        Err(_) => true,
    }
}

/// One cached programme: the stored blob (keys at their empty default left out) and its times.
#[derive(Debug)]
pub struct StoredProgramme {
    pub start_ts: i64,
    pub stop_ts: Option<i64>,
    pub data: Value,
}

/// An EPG's open programme store.
/// A programme `readAiring()` yields.
#[derive(Debug, Clone)]
pub struct Airing {
    pub channel_id: String,
    pub start_ts: i64,
    pub stop_ts: Option<i64>,
    pub title: String,
    pub subtitle: String,
}

pub struct Store {
    connection: Connection,
}

impl Store {
    /// The active cache's SQLite store, or `None` when it predates the store (legacy JSONL
    /// caches) or can't be opened.
    pub fn open(disk: &Path, uuid: &str) -> Option<Self> {
        let path = active_dir(disk, uuid).join(PROGRAMMES_DB_FILE);
        if !path.exists() {
            return None;
        }
        Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
        .map(|connection| Self { connection })
    }

    /// The channels with programmes on these dates, in the order `getCachedProgrammesRange()`
    /// first meets them: by the first date they appear on, then by channel id (each date's
    /// read is ordered by channel).
    pub fn channel_order(&self, dates: &[String], channel_ids: &[String]) -> rusqlite::Result<Vec<String>> {
        let mut statement = self.connection.prepare(
            "SELECT channel_id, MIN(date) AS first_date FROM programmes \
             WHERE date IN (SELECT value FROM json_each(?1)) AND channel_id IN (SELECT value FROM json_each(?2)) \
             GROUP BY channel_id ORDER BY first_date, channel_id",
        )?;
        let rows = statement.query_map(params![json_list(dates), json_list(channel_ids)], |row| row.get(0))?;
        rows.collect()
    }

    /// `readAiring()`: the programmes on air at some point in `[from, to)` on the dates, with
    /// their title and subtitle, in the store's own order (the editor's query has none, so this
    /// one is written the same way).
    pub fn airing(&self, dates: &[String], from: i64, to: i64) -> rusqlite::Result<Vec<Airing>> {
        let placeholders = vec!["?"; dates.len()].join(",");
        let mut statement = self.connection.prepare(&format!(
            "SELECT channel_id, start_ts, stop_ts, json_extract(data, '$.title') AS title, json_extract(data, '$.subtitle') AS subtitle \
             FROM programmes WHERE date IN ({placeholders}) AND start_ts < ? AND (stop_ts IS NULL OR stop_ts > ?)"
        ))?;
        let mut values: Vec<rusqlite::types::Value> = dates
            .iter()
            .map(|date| rusqlite::types::Value::Text(date.clone()))
            .collect();
        values.push(rusqlite::types::Value::Integer(to));
        values.push(rusqlite::types::Value::Integer(from));
        let text = |value: rusqlite::types::Value| match value {
            rusqlite::types::Value::Text(text) => text,
            rusqlite::types::Value::Integer(number) => number.to_string(),
            rusqlite::types::Value::Real(number) => crate::support::numbers::float_to_string(number),
            _ => String::new(),
        };
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            Ok(Airing {
                channel_id: text(row.get(0)?),
                start_ts: row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                stop_ts: row.get(2)?,
                title: text(row.get(3)?),
                subtitle: text(row.get(4)?),
            })
        })?;
        rows.collect()
    }

    /// A channel's programmes across the dates, as the range read leaves them: each date's
    /// rows by start, merged in date order, then stably sorted by start.
    pub fn programmes(&self, channel_id: &str, dates: &[String]) -> rusqlite::Result<Vec<StoredProgramme>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT start_ts, stop_ts, data FROM programmes \
             WHERE channel_id = ?1 AND date IN (SELECT value FROM json_each(?2)) \
             ORDER BY start_ts, date, rowid",
        )?;
        let rows = statement.query_map(params![channel_id, json_list(dates)], |row| {
            let data: String = row.get(2)?;
            Ok(StoredProgramme {
                start_ts: row.get(0)?,
                stop_ts: row.get(1)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })?;
        rows.collect()
    }
}

fn json_list(values: &[String]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".into())
}

/// `EpgProgrammeStore::EMPTY_PROGRAMME`'s keys and values, in order.
fn empty_programme() -> serde_json::Map<String, Value> {
    let mut programme = serde_json::Map::new();
    for (key, value) in [
        ("channel", Value::from("")),
        ("start", Value::Null),
        ("stop", Value::Null),
        ("title", Value::from("")),
        ("subtitle", Value::from("")),
        ("desc", Value::from("")),
        ("category", Value::from("")),
        ("episode_num", Value::from("")),
        ("episode_nums", Value::Array(Vec::new())),
        ("rating", Value::from("")),
        ("icon", Value::from("")),
        ("images", Value::Array(Vec::new())),
        ("new", Value::Bool(false)),
        ("previously_shown", Value::Bool(false)),
        ("premiere", Value::Bool(false)),
        ("urls", Value::Array(Vec::new())),
        ("production_year", Value::Null),
    ] {
        programme.insert(key.into(), value);
    }
    programme
}

/// `EpgProgrammeStore::hydrate()`: the stored blob over the empty programme, with its channel
/// and UTC times.
pub fn hydrate(stored: &Value, channel_id: &str, start_ts: Option<i64>, stop_ts: Option<i64>) -> Value {
    let mut programme = empty_programme();
    if let Value::Object(stored) = stored {
        for (key, value) in stored {
            programme.insert(key.clone(), value.clone());
        }
    }
    let iso = |timestamp: Option<i64>| {
        timestamp
            .and_then(|timestamp| laravel::time::Timestamp::from_second(timestamp).ok())
            .map_or(Value::Null, |at| {
                Value::from(format!("{}.000000Z", at.strftime("%Y-%m-%dT%H:%M:%S")))
            })
    };
    programme.insert("channel".into(), Value::from(channel_id));
    programme.insert("start".into(), iso(start_ts));
    programme.insert("stop".into(), iso(stop_ts));
    Value::Object(programme)
}

impl Store {
    /// `EpgProgrammeStore::read()`: a date's programmes of the channels (all of them without
    /// any), hydrated, by channel then start.
    pub fn read(&self, date: &str, channel_ids: &[String]) -> rusqlite::Result<Vec<(String, Value)>> {
        let mut sql = "SELECT channel_id, start_ts, stop_ts, data FROM programmes WHERE date = ?1".to_owned();
        if !channel_ids.is_empty() {
            sql.push_str(" AND channel_id IN (SELECT value FROM json_each(?2))");
        }
        sql.push_str(" ORDER BY channel_id, start_ts");
        let mut statement = self.connection.prepare_cached(&sql)?;
        let map = |row: &rusqlite::Row<'_>| {
            let channel_id: String = row.get(0)?;
            let data: String = row.get(3)?;
            let stored = serde_json::from_str(&data).unwrap_or(Value::Null);
            let programme = hydrate(&stored, &channel_id, row.get(1)?, row.get(2)?);
            Ok((channel_id, programme))
        };
        if channel_ids.is_empty() {
            statement.query_map(params![date], map)?.collect()
        } else {
            statement
                .query_map(params![date, json_list(channel_ids)], map)?
                .collect()
        }
    }
}

/// An EPG's cached programmes as `EpgCacheService` reads them: its SQLite store, or, for a
/// cache written before the store, the day's JSONL file.
pub enum ProgrammeCache {
    Store(Store),
    Legacy(PathBuf),
}

/// Programmes by channel id, in the order PHP's array first met each channel.
pub type ByChannel = Vec<(String, Vec<Value>)>;

fn push(by_channel: &mut ByChannel, channel_id: String, programmes: impl IntoIterator<Item = Value>) {
    match by_channel.iter_mut().find(|(id, _)| *id == channel_id) {
        Some((_, existing)) => existing.extend(programmes),
        None => by_channel.push((channel_id, programmes.into_iter().collect())),
    }
}

impl ProgrammeCache {
    /// `programmeStore()`, else the legacy files of the active cache directory.
    pub fn open(disk: &Path, uuid: &str) -> Self {
        match Store::open(disk, uuid) {
            Some(store) => Self::Store(store),
            None => Self::Legacy(active_dir(disk, uuid)),
        }
    }

    /// `getCachedProgrammes()`: a date's programmes of the channels (all of them without
    /// any). Read errors are logged and read as none.
    pub fn programmes(&self, date: &str, channel_ids: &[String]) -> ByChannel {
        let mut by_channel = ByChannel::new();
        match self {
            Self::Store(store) => match store.read(date, channel_ids) {
                Ok(rows) => {
                    for (channel_id, programme) in rows {
                        push(&mut by_channel, channel_id, [programme]);
                    }
                }
                Err(error) => tracing::error!("Error reading programme store for date {date}: {error}"),
            },
            Self::Legacy(directory) => {
                let Ok(file) = std::fs::read_to_string(directory.join(format!("programmes-{date}.jsonl"))) else {
                    return by_channel;
                };
                for line in file
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && *line != "0")
                {
                    let Ok(record) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    let (Some(channel), Some(programme)) = (
                        record.get("channel").filter(|value| !value.is_null()),
                        record.get("programme").filter(|value| !value.is_null()),
                    ) else {
                        continue;
                    };
                    if !crate::support::json::truthy(&record) {
                        continue;
                    }
                    let channel_id = crate::support::json::to_string(channel);
                    if !channel_ids.is_empty() && !channel_ids.contains(&channel_id) {
                        continue;
                    }
                    push(&mut by_channel, channel_id, [programme.clone()]);
                }
            }
        }
        by_channel
    }

    /// `getCachedProgrammesRange()`: each date's programmes from `start` to `end`, each
    /// channel's then sorted by start (as strings, ties kept in order).
    pub fn programmes_range(
        &self,
        start: laravel::time::civil::Date,
        end: laravel::time::civil::Date,
        channel_ids: &[String],
    ) -> ByChannel {
        let mut by_channel = ByChannel::new();
        let mut date = start;
        while date <= end {
            for (channel_id, programmes) in self.programmes(&date.strftime("%Y-%m-%d").to_string(), channel_ids) {
                push(&mut by_channel, channel_id, programmes);
            }
            let Ok(next) = date.tomorrow() else {
                break;
            };
            date = next;
        }
        for (_, programmes) in &mut by_channel {
            programmes.sort_by_key(start_text);
        }
        by_channel
    }
}

/// A programme's `start` as `strcmp()` reads it.
pub fn start_text(programme: &Value) -> String {
    programme
        .get("start")
        .filter(|start| !start.is_null())
        .map(crate::support::json::to_string)
        .unwrap_or_default()
}
