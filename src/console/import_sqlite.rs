//! `db:import-sqlite`: the one-time move of an old SQLite install into PostgreSQL, replacing the
//! Python script that rebuilt the old schema and left the PHP migrations to bring it up to date.
//! The PostgreSQL database is migrated first (the squashed schema), then each of its tables gets
//! the SQLite rows of the columns both have, cast to the column's type by PostgreSQL itself
//! (`json_populate_recordset`). Settings are merged over the defaults, so a setting newer than
//! the install keeps its default; the rest of the tables are emptied first.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use laravel::console::{Console, command};
use laravel::db::{self, AssertSqlSafe};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Number, Value};

/// The old container's database.
const DEFAULT_PATH: &str = "/var/www/config/database/database.sqlite";

/// Rows sent to PostgreSQL per statement.
const BATCH: usize = 500;

/// Tables never copied: the schema's record of its migrations, and what is only ever transient
/// (caches, sessions, queued and failed jobs, Telescope's entries).
const SKIPPED: &[&str] = &[
    "migrations",
    "cache",
    "cache_locks",
    "sessions",
    "jobs",
    "job_batches",
    "failed_jobs",
    "telescope_entries",
    "telescope_entries_tags",
    "telescope_monitoring",
];

/// Move an old SQLite install's data into this PostgreSQL database, which `migrate` has built.
#[command("db:import-sqlite")]
pub async fn import_sqlite(
    /// The SQLite database to read (by default, the old container's).
    path: Option<String>,
    /// Replace what the PostgreSQL database already holds.
    #[arg(long)]
    force: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let path = PathBuf::from(path.unwrap_or_else(|| DEFAULT_PATH.to_owned()));
    if !path.is_file() {
        return Err(laravel::Error::msg(format!(
            "The SQLite database {} doesn't exist.",
            path.display()
        )));
    }
    if !db::default_connection()?.schema().has_table("users").await? {
        return Err(laravel::Error::msg(
            "PostgreSQL has no tables yet: run `migrate` first.",
        ));
    }
    if !force && db::table("users").exists().await? {
        return Err(laravel::Error::msg(
            "PostgreSQL already holds users: pass --force to replace its data with the SQLite install's.",
        ));
    }

    // Merge a WAL file in first; a read-only copy can't, and needn't if there's none
    let checkpoint = path.clone();
    laravel::task::spawn_blocking(move || {
        Connection::open(&checkpoint).and_then(|sqlite| sqlite.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);"))
    })
    .await?
    .ok();
    let source = path.clone();
    let sqlite_tables = laravel::task::spawn_blocking(move || sqlite_columns(&source))
        .await?
        .map_err(laravel::Error::msg)?;
    let tables = postgres_tables().await?;

    // One transaction: a failure leaves the database as it was. The foreign keys come off for
    // the copy (the schema's keys form cycles, so no table order satisfies them), the rows they
    // would have refused are cleared as each key's ON DELETE rule would have, and they go back on.
    let report = db::transaction(async |_| {
        let keys = foreign_keys().await?;
        for key in &keys {
            run(format!("ALTER TABLE {} DROP CONSTRAINT {}", quote(&key.table), quote(&key.name))).await?;
        }
        // Emptied first (settings keep their defaults, merged over below)
        let emptied: Vec<String> = tables
            .keys()
            .filter(|table| table.as_str() != "settings")
            .map(|table| quote(table))
            .collect();
        if !emptied.is_empty() {
            run(format!("TRUNCATE {} RESTART IDENTITY", emptied.join(", "))).await?;
        }
        let mut report = Vec::new();
        for (table, target) in &tables {
            let Some(sqlite) = sqlite_tables.get(table) else {
                continue;
            };
            let columns: Vec<&Column> = target.iter().filter(|column| sqlite.contains(&column.name)).collect();
            if columns.is_empty() {
                continue;
            }
            let (copied, skipped) = copy_table(&path, table, &columns).await?;
            let note = if skipped > 0 {
                format!(" ({skipped} skipped: duplicates or values this version refuses)")
            } else {
                String::new()
            };
            report.push(format!("  {table}: {copied} row(s){note}"));
        }
        // Copied after the migration that marks the links from before they had an owner
        db::table("channel_failovers")
            .update(db::Values::new().set("origin_unknown", true))
            .await?;
        let orphans = clear_orphans(&keys).await?;
        if orphans > 0 {
            report.push(format!(
                "{orphans} row(s) referenced records that no longer exist, and were removed (or unlinked) as PostgreSQL would have."
            ));
        }
        for key in &keys {
            restore_key(key).await?;
        }
        reset_sequences().await?;
        laravel::Result::Ok(report)
    })
    .await?;
    for line in report {
        console.line(line);
    }

    let missing = missing_migrations(&path).await?;
    if missing > 0 {
        console.line(format!(
            "The SQLite install was {missing} migration(s) behind this version: their new columns start empty or at their defaults."
        ));
    }
    console.success("The SQLite install is now in PostgreSQL.");
    Ok(())
}

/// A PostgreSQL column the copy writes.
struct Column {
    name: String,
    data_type: String,
    /// Its default, for a NOT NULL column the SQLite row leaves null.
    fallback: Option<String>,
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Each SQLite table's column names.
fn sqlite_columns(path: &Path) -> Result<HashMap<String, HashSet<String>>, String> {
    let sqlite =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|error| error.to_string())?;
    let mut statement = sqlite
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .map_err(|error| error.to_string())?;
    let names: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|error| error.to_string())?;
    let mut tables = HashMap::new();
    for name in names {
        let mut info = sqlite
            .prepare(&format!("PRAGMA table_info({})", quote(&name)))
            .map_err(|error| error.to_string())?;
        let columns: HashSet<String> = info
            .query_map([], |row| row.get(1))
            .and_then(Iterator::collect)
            .map_err(|error| error.to_string())?;
        tables.insert(name, columns);
    }
    Ok(tables)
}

/// The public tables to copy into, each with its columns.
async fn postgres_tables() -> laravel::Result<BTreeMap<String, Vec<Column>>> {
    // The catalog has no model
    let rows = db::query!(
        "SELECT c.table_name, c.column_name, c.data_type, c.is_nullable, c.column_default \
         FROM information_schema.columns c \
         JOIN information_schema.tables t ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
         WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE' AND c.is_generated = 'NEVER' \
         ORDER BY c.table_name, c.ordinal_position"
    )
    .select()
    .await?;
    let mut tables: BTreeMap<String, Vec<Column>> = BTreeMap::new();
    for row in rows {
        let table: String = row.try_get("table_name")?;
        if SKIPPED.contains(&table.as_str()) {
            continue;
        }
        let nullable: String = row.try_get("is_nullable")?;
        let default: Option<String> = row.try_get("column_default")?;
        let data_type: String = row.try_get("data_type")?;
        // JSON's null reads back as SQL's, which a required JSON column holds as `null`
        let fallback = match (nullable.as_str(), default, data_type.as_str()) {
            ("NO", Some(default), _) => Some(default),
            ("NO", None, "json" | "jsonb") => Some(format!("'null'::{data_type}")),
            _ => None,
        };
        tables.entry(table).or_default().push(Column {
            name: row.try_get("column_name")?,
            data_type,
            fallback,
        });
    }
    Ok(tables)
}

/// A batch of SQLite rows, as JSON objects of the copied columns, from after `after`'s rowid.
fn read_batch(
    path: &Path,
    table: &str,
    columns: &[(String, String)],
    after: i64,
) -> Result<(Vec<Value>, Option<i64>), String> {
    let sqlite =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|error| error.to_string())?;
    let list: Vec<String> = columns.iter().map(|(name, _)| quote(name)).collect();
    let mut statement = sqlite
        .prepare(&format!(
            "SELECT rowid, {} FROM {} WHERE rowid > ?1 ORDER BY rowid LIMIT {BATCH}",
            list.join(", "),
            quote(table)
        ))
        .map_err(|error| error.to_string())?;
    let mut rows = statement.query([after]).map_err(|error| error.to_string())?;
    let mut batch = Vec::new();
    let mut last = None;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        last = Some(row.get::<_, i64>(0).map_err(|error| error.to_string())?);
        let mut object = Map::new();
        for (index, (name, data_type)) in columns.iter().enumerate() {
            let value = row.get_ref(index + 1).map_err(|error| error.to_string())?;
            object.insert(name.clone(), json_value(value, data_type));
        }
        batch.push(Value::Object(object));
    }
    Ok((batch, last))
}

/// A SQLite value as the JSON `json_populate_recordset` reads into a column of `data_type`.
fn json_value(value: ValueRef<'_>, data_type: &str) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => Number::from_f64(number).map_or(Value::Null, Value::Number),
        ValueRef::Text(bytes) => {
            // PostgreSQL text can't hold a NUL
            let text = String::from_utf8_lossy(bytes).replace('\0', "");
            if matches!(data_type, "json" | "jsonb") {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            } else {
                Value::String(text)
            }
        }
        ValueRef::Blob(bytes) if data_type == "bytea" => Value::String(format!(
            "\\x{}",
            bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        )),
        ValueRef::Blob(bytes) => Value::String(String::from_utf8_lossy(bytes).replace('\0', "")),
    }
}

/// Copy one table's rows, a batch at a time; a batch PostgreSQL refuses goes row by row, and the
/// rows it still refuses (a duplicate SQLite never checked) are skipped.
async fn copy_table(path: &Path, table: &str, columns: &[&Column]) -> laravel::Result<(usize, usize)> {
    let names: Vec<String> = columns.iter().map(|column| quote(&column.name)).collect();
    let values: Vec<String> = columns
        .iter()
        .map(|column| match &column.fallback {
            Some(fallback) => format!("COALESCE(r.{}, {fallback})", quote(&column.name)),
            None => format!("r.{}", quote(&column.name)),
        })
        .collect();
    let conflict = if table == "settings" {
        " ON CONFLICT (\"group\", name) DO UPDATE SET payload = EXCLUDED.payload, locked = EXCLUDED.locked"
    } else {
        ""
    };
    // Names read from the catalog and quoted; the rows are bound
    let sql = format!(
        "INSERT INTO {table} ({names}) SELECT {values} FROM json_populate_recordset(NULL::{table}, $1::text::json) AS r{conflict}",
        table = quote(table),
        names = names.join(", "),
        values = values.join(", "),
    );
    let read: Vec<(String, String)> = columns
        .iter()
        .filter(|column| table != "settings" || column.name != "id")
        .map(|column| (column.name.clone(), column.data_type.clone()))
        .collect();
    let insert = |rows: &[Value]| {
        let sql = sql.clone();
        let rows = Value::Array(rows.to_vec()).to_string();
        // In a savepoint, so a refused one leaves the import's transaction usable
        db::transaction(async move |_| {
            db::default_connection()?
                .query(AssertSqlSafe(sql))
                .bind(rows)
                .statement()
                .await
        })
    };
    let (mut copied, mut skipped) = (0, 0);
    let mut after = i64::MIN;
    loop {
        let (source, name, list) = (path.to_path_buf(), table.to_owned(), read.clone());
        let (batch, last) = laravel::task::spawn_blocking(move || read_batch(&source, &name, &list, after))
            .await?
            .map_err(laravel::Error::msg)?;
        let Some(last) = last else {
            break;
        };
        after = last;
        if insert(&batch).await.is_ok() {
            copied += batch.len();
            continue;
        }
        for row in &batch {
            match insert(std::slice::from_ref(row)).await {
                Ok(_) => copied += 1,
                Err(error) => {
                    if skipped == 0 {
                        tracing::warn!(table, %error, "A SQLite row was skipped");
                    }
                    skipped += 1;
                }
            }
        }
    }
    Ok((copied, skipped))
}

/// Every serial column's sequence moved past the copied ids.
async fn reset_sequences() -> laravel::Result<()> {
    // The catalog has no model
    let rows = db::query!(
        "SELECT table_name, column_name FROM information_schema.columns \
         WHERE table_schema = current_schema() AND column_default LIKE 'nextval(%'"
    )
    .select()
    .await?;
    for row in rows {
        let table: String = row.try_get("table_name")?;
        let column: String = row.try_get("column_name")?;
        let literal = |text: &str| format!("'{}'", text.replace('\'', "''"));
        let (sequence_table, sequence_column) = (literal(&quote(&table)), literal(&column));
        // Names read from the catalog, quoted
        db::default_connection()?
            .query(AssertSqlSafe(format!(
                "SELECT setval(pg_get_serial_sequence({sequence_table}, {sequence_column}), COALESCE(MAX({column}), 1), MAX({column}) IS NOT NULL) FROM {table}",
                column = quote(&column),
                table = quote(&table),
            )))
            .unprepared()
            .await?;
    }
    Ok(())
}

/// How many of this version's migrations the SQLite install never ran.
async fn missing_migrations(path: &Path) -> laravel::Result<usize> {
    let source = path.to_path_buf();
    let ran: HashSet<String> = laravel::task::spawn_blocking(move || -> rusqlite::Result<HashSet<String>> {
        let sqlite = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut statement = sqlite.prepare("SELECT migration FROM migrations")?;
        statement.query_map([], |row| row.get(0))?.collect()
    })
    .await?
    .unwrap_or_default();
    let ours: Vec<String> = db::table("migrations").pluck("migration").await?;
    Ok(ours.iter().filter(|migration| !ran.contains(*migration)).count())
}

/// A DDL statement over names read from the catalog, quoted.
async fn run(sql: String) -> laravel::Result<()> {
    db::default_connection()?.query(AssertSqlSafe(sql)).unprepared().await?;
    Ok(())
}

/// A foreign key, as the schema defines it.
struct ForeignKey {
    name: String,
    table: String,
    definition: String,
    /// One column to one, which orphans are cleared for.
    single: Option<(String, String, String)>,
    /// `ON DELETE SET NULL`.
    nulls: bool,
}

async fn foreign_keys() -> laravel::Result<Vec<ForeignKey>> {
    // The catalog has no model
    let rows = db::query!(
        "SELECT k.conname, c.relname AS child, p.relname AS parent, pg_get_constraintdef(k.oid) AS definition, \
         k.confdeltype::text AS on_delete, cardinality(k.conkey) AS width, \
         (SELECT attname FROM pg_attribute WHERE attrelid = k.conrelid AND attnum = k.conkey[1])::text AS child_column, \
         (SELECT attname FROM pg_attribute WHERE attrelid = k.confrelid AND attnum = k.confkey[1])::text AS parent_column \
         FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid JOIN pg_class p ON p.oid = k.confrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE k.contype = 'f' AND n.nspname = current_schema() ORDER BY c.relname, k.conname"
    )
    .select()
    .await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        let width: i32 = row.try_get("width")?;
        let on_delete: String = row.try_get("on_delete")?;
        keys.push(ForeignKey {
            name: row.try_get("conname")?,
            table: row.try_get("child")?,
            definition: row.try_get("definition")?,
            single: (width == 1)
                .then(|| -> laravel::Result<_> {
                    Ok((
                        row.try_get("child_column")?,
                        row.try_get("parent")?,
                        row.try_get("parent_column")?,
                    ))
                })
                .transpose()?,
            nulls: on_delete == "n",
        });
    }
    Ok(keys)
}

/// The rows whose key points at nothing, deleted (or, for `ON DELETE SET NULL`, unlinked) until
/// none are left, since a deleted row can orphan others.
async fn clear_orphans(keys: &[ForeignKey]) -> laravel::Result<u64> {
    let mut total = 0;
    for _ in 0..20 {
        let mut pass = 0;
        for key in keys {
            let Some((column, parent, parent_column)) = &key.single else {
                continue;
            };
            let orphaned = format!(
                "{column} IS NOT NULL AND NOT EXISTS (SELECT 1 FROM {parent} p WHERE p.{parent_column} = {table}.{column})",
                column = quote(column),
                parent = quote(parent),
                parent_column = quote(parent_column),
                table = quote(&key.table),
            );
            let sql = if key.nulls {
                format!(
                    "UPDATE {} SET {} = NULL WHERE {orphaned}",
                    quote(&key.table),
                    quote(column)
                )
            } else {
                format!("DELETE FROM {} WHERE {orphaned}", quote(&key.table))
            };
            // Names read from the catalog, quoted
            pass += db::default_connection()?
                .query(AssertSqlSafe(sql))
                .statement()
                .await?
                .rows_affected();
        }
        total += pass;
        if pass == 0 {
            break;
        }
    }
    Ok(total)
}

/// A key back on; one whose rows still disagree (a key over several columns) comes back
/// `NOT VALID`, checking new rows only.
async fn restore_key(key: &ForeignKey) -> laravel::Result<()> {
    let add = format!(
        "ALTER TABLE {} ADD CONSTRAINT {} {}",
        quote(&key.table),
        quote(&key.name),
        key.definition
    );
    let checked = add.clone();
    if db::transaction(async move |_| run(checked).await).await.is_ok() {
        return Ok(());
    }
    tracing::warn!(
        key = key.name,
        "A foreign key came back NOT VALID: some of its rows point at nothing"
    );
    run(format!("{add} NOT VALID")).await
}
