//! `SchedulesDirectCacheStore`: the single-file SQLite store of an EPG's SchedulesDirect source
//! data, so a sync only downloads the lineups, station-days and programs whose modified stamp
//! or MD5 changed since the last one. It's disposable: a file that can't be opened, or was
//! written with a different schema version, is deleted and started again, which only costs one
//! full download. Payloads are stored as deflated JSON.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value as Sql};
use serde_json::Value;

/// `SCHEMA_VERSION`: bumped when the schema or the cached program fields change.
const SCHEMA_VERSION: i64 = 2;

/// Bound parameters per `IN (...)` list.
const MAX_IN_PARAMS: usize = 500;

pub struct CacheStore {
    connection: Connection,
    /// The generation of the sync using this store; rows it doesn't touch are pruned.
    sync_generation: i64,
}

/// One station-day of a `/schedules` response to cache.
pub struct ScheduleRow {
    pub station_id: String,
    pub date: String,
    pub md5: String,
    pub schedule: Value,
}

/// One `/programs` program to cache.
pub struct ProgramRow {
    pub program_id: String,
    pub md5: String,
    pub data: Value,
}

/// A cached program's data and artwork JSON.
pub struct UsedProgram {
    pub program_id: String,
    pub data: String,
    pub artwork: Option<String>,
}

impl CacheStore {
    /// `open()`: the cache file at `path`, created if needed, and started again when it's
    /// unreadable or from another schema version.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        match Self::connect(path) {
            Ok(store) => Ok(store),
            Err(_) => {
                delete_files(path);
                Self::connect(path)
            }
        }
    }

    fn connect(path: &Path) -> rusqlite::Result<Self> {
        let mut connection = new_connection(path)?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            drop(connection);
            delete_files(path);
            connection = new_connection(path)?;
            create_schema(&connection)?;
        }
        Ok(Self {
            connection,
            sync_generation: 0,
        })
    }

    /// `beginSync()`: every program this sync writes or uses is marked with a new generation.
    pub fn begin_sync(&mut self) -> rusqlite::Result<()> {
        let current: Option<String> = self
            .connection
            .query_row("SELECT value FROM meta WHERE key = 'sync_generation'", [], |row| {
                row.get(0)
            })
            .optional()?;
        let generation = current.map_or(0, |value| crate::support::numbers::int(&value)) + 1;
        self.connection.execute(
            "INSERT INTO meta (key, value) VALUES ('sync_generation', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [generation.to_string()],
        )?;
        self.sync_generation = generation;
        Ok(())
    }

    /// The cached lineup, when it was stored with the same modified stamp.
    pub fn lineup(&self, lineup_id: &str, modified: &str) -> rusqlite::Result<Option<Value>> {
        let data: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT data FROM lineups WHERE lineup_id = ? AND modified = ?",
                [lineup_id, modified],
                |row| row.get(0),
            )
            .optional()?;
        Ok(data
            .and_then(|data| serde_json::from_str::<Value>(&decode(&data)).ok())
            .filter(is_array))
    }

    pub fn put_lineup(&self, lineup_id: &str, modified: &str, lineup: &Value) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT OR REPLACE INTO lineups (lineup_id, modified, data) VALUES (?, ?, ?)",
            rusqlite::params![lineup_id, modified, encode(lineup)],
        )?;
        Ok(())
    }

    /// The cached MD5 of each station-day, keyed by station ID then date.
    pub fn schedule_md5s(
        &self,
        station_ids: &[String],
        dates: &[String],
    ) -> rusqlite::Result<HashMap<String, HashMap<String, String>>> {
        let mut md5s: HashMap<String, HashMap<String, String>> = HashMap::new();
        self.select_station_days("station_id, date, md5", station_ids, dates, |row| {
            let station_id: String = row.get(0)?;
            md5s.entry(station_id).or_default().insert(row.get(1)?, row.get(2)?);
            Ok(())
        })?;
        Ok(md5s)
    }

    /// The cached schedules of the given station-days (dates keyed by station ID).
    pub fn schedules(&self, dates_by_station: &[(String, Vec<String>)]) -> rusqlite::Result<Vec<Value>> {
        let mut all_dates: Vec<String> = Vec::new();
        for (_, dates) in dates_by_station {
            for date in dates {
                if !all_dates.contains(date) {
                    all_dates.push(date.clone());
                }
            }
        }
        let station_ids: Vec<String> = dates_by_station.iter().map(|(station, _)| station.clone()).collect();
        let wanted: HashMap<&str, &Vec<String>> = dates_by_station
            .iter()
            .map(|(station, dates)| (station.as_str(), dates))
            .collect();
        let mut schedules = Vec::new();
        self.select_station_days("station_id, date, data", &station_ids, &all_dates, |row| {
            let station_id: String = row.get(0)?;
            let date: String = row.get(1)?;
            if wanted
                .get(station_id.as_str())
                .is_some_and(|dates| dates.contains(&date))
            {
                let data: Vec<u8> = row.get(2)?;
                if let Ok(schedule) = serde_json::from_str::<Value>(&decode(&data))
                    && is_array(&schedule)
                {
                    schedules.push(schedule);
                }
            }
            Ok(())
        })?;
        Ok(schedules)
    }

    fn select_station_days(
        &self,
        columns: &str,
        station_ids: &[String],
        dates: &[String],
        mut each: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<()>,
    ) -> rusqlite::Result<()> {
        if station_ids.is_empty() || dates.is_empty() {
            return Ok(());
        }
        let date_placeholders = placeholders(dates.len());
        for chunk in station_ids.chunks(MAX_IN_PARAMS) {
            let mut statement = self.connection.prepare(&format!(
                "SELECT {columns} FROM schedules WHERE station_id IN ({}) AND date IN ({date_placeholders})",
                placeholders(chunk.len())
            ))?;
            let mut rows = statement.query(params_from_iter(chunk.iter().chain(dates)))?;
            while let Some(row) = rows.next()? {
                each(row)?;
            }
        }
        Ok(())
    }

    pub fn put_schedules(&mut self, rows: &[ScheduleRow]) -> rusqlite::Result<()> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction
                .prepare("INSERT OR REPLACE INTO schedules (station_id, date, md5, data) VALUES (?, ?, ?, ?)")?;
            for row in rows {
                statement.execute(rusqlite::params![
                    row.station_id,
                    row.date,
                    row.md5,
                    encode(&row.schedule)
                ])?;
            }
        }
        transaction.commit()
    }

    /// The cached MD5 of each program, keyed by programID.
    pub fn program_md5s(&self, program_ids: &[String]) -> rusqlite::Result<HashMap<String, String>> {
        let mut md5s = HashMap::new();
        for chunk in program_ids.chunks(MAX_IN_PARAMS) {
            let mut statement = self.connection.prepare(&format!(
                "SELECT program_id, md5 FROM programs WHERE program_id IN ({})",
                placeholders(chunk.len())
            ))?;
            let mut rows = statement.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                md5s.insert(row.get(0)?, row.get(1)?);
            }
        }
        Ok(md5s)
    }

    /// Insert or replace programs. A replaced program keeps its cached artwork, which its MD5
    /// doesn't cover.
    pub fn put_programs(&mut self, rows: &[ProgramRow]) -> rusqlite::Result<()> {
        let generation = self.sync_generation;
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare(
                "INSERT INTO programs (program_id, md5, data, last_used_sync) VALUES (?, ?, ?, ?) \
                 ON CONFLICT(program_id) DO UPDATE SET md5 = excluded.md5, data = excluded.data, last_used_sync = excluded.last_used_sync",
            )?;
            for row in rows {
                statement.execute(rusqlite::params![
                    row.program_id,
                    row.md5,
                    encode(&row.data),
                    generation
                ])?;
            }
        }
        transaction.commit()
    }

    /// The given programs whose artwork was never fetched, was fetched before
    /// `fetched_before`, or had none when last checked before `missing_checked_before`.
    pub fn programs_needing_artwork(
        &self,
        program_ids: &[String],
        fetched_before: i64,
        missing_checked_before: i64,
    ) -> rusqlite::Result<Vec<String>> {
        let mut needing = Vec::new();
        for chunk in program_ids.chunks(MAX_IN_PARAMS) {
            let mut statement = self.connection.prepare(&format!(
                "SELECT program_id FROM programs WHERE program_id IN ({}) AND (artwork_fetched_at IS NULL OR artwork_fetched_at < ? OR (artwork IS NULL AND artwork_fetched_at < ?))",
                placeholders(chunk.len())
            ))?;
            let values = chunk
                .iter()
                .map(|id| Sql::Text(id.clone()))
                .chain([Sql::Integer(fetched_before), Sql::Integer(missing_checked_before)]);
            let mut rows = statement.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                needing.push(row.get(0)?);
            }
        }
        Ok(needing)
    }

    /// Store the fetched artwork of each program; programs without an entry have none.
    pub fn put_artwork(
        &mut self,
        program_ids: &[String],
        artwork: &HashMap<String, Value>,
        fetched_at: i64,
    ) -> rusqlite::Result<()> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement =
                transaction.prepare("UPDATE programs SET artwork = ?, artwork_fetched_at = ? WHERE program_id = ?")?;
            for program_id in program_ids {
                let encoded = artwork.get(program_id).map(encode);
                statement.execute(rusqlite::params![encoded, fetched_at, program_id])?;
            }
        }
        transaction.commit()
    }

    /// The cached data and artwork JSON of the given programs, marking each as used by this
    /// sync.
    pub fn use_programs(&mut self, program_ids: &[String]) -> rusqlite::Result<Vec<UsedProgram>> {
        let generation = self.sync_generation;
        let transaction = self.connection.transaction()?;
        let mut used = Vec::new();
        for chunk in program_ids.chunks(MAX_IN_PARAMS) {
            let marks = placeholders(chunk.len());
            transaction.execute(
                &format!("UPDATE programs SET last_used_sync = ? WHERE program_id IN ({marks})"),
                params_from_iter(
                    std::iter::once(Sql::Integer(generation)).chain(chunk.iter().map(|id| Sql::Text(id.clone()))),
                ),
            )?;
            let mut statement = transaction.prepare(&format!(
                "SELECT program_id, data, artwork FROM programs WHERE program_id IN ({marks})"
            ))?;
            let mut rows = statement.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                let data: Vec<u8> = row.get(1)?;
                let artwork: Option<Vec<u8>> = row.get(2)?;
                used.push(UsedProgram {
                    program_id: row.get(0)?,
                    data: decode(&data),
                    artwork: artwork.map(|artwork| decode(&artwork)),
                });
            }
        }
        transaction.commit()?;
        Ok(used)
    }

    /// `prune()`: drop station-days before `first_date`, stations and lineups no longer
    /// selected, and programs this sync never used.
    pub fn prune(&mut self, first_date: &str, station_ids: &[String], lineup_ids: &[String]) -> rusqlite::Result<()> {
        let generation = self.sync_generation;
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM schedules WHERE date < ?", [first_date])?;

        let stations: Vec<String> = {
            let mut statement = transaction.prepare("SELECT DISTINCT station_id FROM schedules")?;
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let removed: Vec<String> = stations
            .into_iter()
            .filter(|station| !station_ids.contains(station))
            .collect();
        for chunk in removed.chunks(MAX_IN_PARAMS) {
            transaction.execute(
                &format!(
                    "DELETE FROM schedules WHERE station_id IN ({})",
                    placeholders(chunk.len())
                ),
                params_from_iter(chunk),
            )?;
        }

        if lineup_ids.is_empty() {
            transaction.execute("DELETE FROM lineups", [])?;
        } else {
            transaction.execute(
                &format!(
                    "DELETE FROM lineups WHERE lineup_id NOT IN ({})",
                    placeholders(lineup_ids.len())
                ),
                params_from_iter(lineup_ids),
            )?;
        }

        transaction.execute("DELETE FROM programs WHERE last_used_sync < ?", [generation])?;
        transaction.commit()
    }
}

fn new_connection(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(std::time::Duration::from_millis(5000))?;
    connection.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;")?;
    Ok(connection)
}

fn create_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(&format!(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE lineups (lineup_id TEXT PRIMARY KEY, modified TEXT NOT NULL, data BLOB NOT NULL);
         CREATE TABLE schedules (station_id TEXT NOT NULL, date TEXT NOT NULL, md5 TEXT NOT NULL, data BLOB NOT NULL, PRIMARY KEY (station_id, date));
         CREATE TABLE programs (program_id TEXT PRIMARY KEY, md5 TEXT NOT NULL, data BLOB NOT NULL, artwork BLOB, artwork_fetched_at INTEGER, last_used_sync INTEGER NOT NULL);
         CREATE INDEX programs_last_used_sync ON programs (last_used_sync);
         PRAGMA user_version={SCHEMA_VERSION};"
    ))
}

fn delete_files(path: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        let _ = std::fs::remove_file(file);
    }
}

fn placeholders(count: usize) -> String {
    vec!["?"; count].join(",")
}

/// PHP's `is_array()` of a decoded payload.
fn is_array(value: &Value) -> bool {
    matches!(value, Value::Array(_) | Value::Object(_))
}

/// `gzdeflate(json_encode($value), 6)`.
fn encode(value: &Value) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    let json = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let _ = encoder.write_all(&json);
    encoder.finish().unwrap_or_default()
}

/// `@gzinflate($payload) ?: '{}'`.
fn decode(payload: &[u8]) -> String {
    let mut json = String::new();
    match DeflateDecoder::new(payload).read_to_string(&mut json) {
        Ok(_) if !json.is_empty() => json,
        _ => "{}".into(),
    }
}
