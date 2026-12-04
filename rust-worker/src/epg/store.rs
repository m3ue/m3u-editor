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
