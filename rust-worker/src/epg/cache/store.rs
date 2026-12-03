//! The write side of `App\Services\EpgProgrammeStore`: same table, pragmas, index, duplicate
//! removal, compaction and atomic swap, so the editor's readers can't tell who wrote it.

use std::fs;
use std::path::{Path, PathBuf};

use laravel::str;
use rusqlite::{CachedStatement, Connection, params};

const COMMIT_EVERY: usize = 2000;

pub struct StoreWriter {
    connection: Option<Connection>,
    building_path: PathBuf,
    final_path: PathBuf,
    pending_rows: usize,
    inserted_rows: usize,
}

impl StoreWriter {
    /// `beginWrite()`: builds into a unique `.building-*` sidecar next to the final path.
    pub fn begin(final_path: &Path) -> rusqlite::Result<Self> {
        let suffix = format!(
            ".building-{}-{}",
            std::process::id(),
            &str::uuid().simple().to_string()[..8]
        );
        let building_path = PathBuf::from(format!("{}{suffix}", final_path.display()));
        if let Some(directory) = final_path.parent() {
            let _ = fs::create_dir_all(directory);
        }
        let _ = fs::remove_file(&building_path);

        let connection = Connection::open(&building_path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=OFF;
             PRAGMA synchronous=OFF;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-8000;",
        )?;
        connection.execute(
            "CREATE TABLE programmes (channel_id TEXT NOT NULL, date TEXT NOT NULL, start_ts INTEGER NOT NULL, stop_ts INTEGER, data TEXT NOT NULL)",
            [],
        )?;
        connection.execute_batch("BEGIN")?;

        Ok(Self {
            connection: Some(connection),
            building_path,
            final_path: final_path.to_path_buf(),
            pending_rows: 0,
            inserted_rows: 0,
        })
    }

    pub fn insert(
        &mut self,
        channel_id: &str,
        date: &str,
        start_ts: i64,
        stop_ts: Option<i64>,
        data: &str,
    ) -> rusqlite::Result<()> {
        let connection = self.connection.as_ref().expect("an open store");
        insert_statement(connection)?.execute(params![channel_id, date, start_ts, stop_ts, data])?;
        self.inserted_rows += 1;
        self.pending_rows += 1;

        if self.pending_rows >= COMMIT_EVERY {
            connection.execute_batch("COMMIT; BEGIN")?;
            self.pending_rows = 0;
        }

        Ok(())
    }

    /// `finish()`: commit, index, drop exact duplicates, compact when they were most of the
    /// file, and rename into place. Returns the number of duplicates removed.
    pub fn finish(mut self) -> Result<u64, String> {
        let connection = self.connection.take().expect("an open store");
        let result = (|| -> rusqlite::Result<(u64, Option<PathBuf>)> {
            if !connection.is_autocommit() {
                connection.execute_batch("COMMIT")?;
            }
            connection.execute(
                "CREATE INDEX programmes_date_channel ON programmes (date, channel_id, start_ts)",
                [],
            )?;
            let duplicates = connection.execute(
                "DELETE FROM programmes WHERE EXISTS (SELECT 1 FROM programmes earlier WHERE earlier.date = programmes.date AND earlier.channel_id = programmes.channel_id AND earlier.start_ts = programmes.start_ts AND earlier.stop_ts IS programmes.stop_ts AND earlier.data = programmes.data AND earlier.rowid < programmes.rowid)",
                [],
            )? as u64;

            // Compaction is only an optimization; a failure keeps the uncompacted store
            let compacted = if duplicates * 2 > self.inserted_rows as u64 {
                let path = PathBuf::from(format!("{}.compact", self.building_path.display()));
                match connection.execute("VACUUM INTO ?1", [path.to_string_lossy()]) {
                    Ok(_) => Some(path),
                    Err(_) => {
                        let _ = fs::remove_file(&path);
                        None
                    }
                }
            } else {
                None
            };

            Ok((duplicates, compacted))
        })();
        drop(connection);

        let (duplicates, compacted) = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = fs::remove_file(&self.building_path);
                return Err(error.to_string());
            }
        };

        if let Some(compacted) = compacted {
            let _ = fs::remove_file(&self.building_path);
            self.building_path = compacted;
        }

        if fs::rename(&self.building_path, &self.final_path).is_err() {
            let _ = fs::remove_file(&self.building_path);
            return Err(format!(
                "Failed to move EPG programme store into place at {}",
                self.final_path.display()
            ));
        }

        Ok(duplicates)
    }

    /// `discard()`: drop the half-written sidecar, leaving any existing store untouched.
    pub fn discard(mut self) {
        self.connection = None;
        let _ = fs::remove_file(&self.building_path);
    }
}

fn insert_statement(connection: &Connection) -> rusqlite::Result<CachedStatement<'_>> {
    connection
        .prepare_cached("INSERT INTO programmes (channel_id, date, start_ts, stop_ts, data) VALUES (?, ?, ?, ?, ?)")
}
