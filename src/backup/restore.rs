//! `RestoreBackup`, over wnx/laravel-backup-restore's `backup:restore --reset`: the archive's
//! database dumps checked, the database emptied, and the dumps imported with `psql` (or
//! `pg_restore` for a custom-format dump), migrated after. The uploaded playlist and EPG files in an archive are never restored.
//! A backup from before v0.14.0 is refused before anything is dropped, as `migrate` refuses such a
//! database: the migrations it would need aren't ported.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use laravel::process::Process;
use regex::bytes::Regex;

use crate::notifications::Notification;

/// `VerifyDumpsAction::BYTES_TO_INSPECT`: how much of a dump is looked through for statements.
const BYTES_TO_INSPECT: usize = 1_048_576;

/// The line that starts a COPY's data, which runs to its `\.` line.
static COPY_FROM_STDIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*COPY\s.*\sFROM\s+stdin\s*;\s*\n?$").expect("valid pattern"));

/// `RestoreBackup::handle()`: restore the archive at `path` on the `local` disk. The admin hears
/// how it went; a failure is reported, never returned.
pub async fn restore(path: &str) -> laravel::Result<()> {
    let outcome = async {
        // Flush the jobs table
        laravel::db::table("jobs").delete().await?;
        restore_archive(path).await?;
        // If restoring from an older version of the app, make sure we run migrations
        migrate().await?;
        // Pause to allow the restore to complete
        laravel::task::sleep(Duration::from_secs(3)).await;
        laravel::Result::Ok(())
    }
    .await;

    notify(path, outcome).await
}

async fn notify(path: &str, outcome: laravel::Result<()>) -> laravel::Result<()> {
    let (notification, title, message) = match outcome {
        Ok(()) => (
            Notification::success(),
            "Backup restored successfully",
            format!("Backup restored successfully - restored: \"{path}\""),
        ),
        Err(error) => {
            tracing::error!(error = %error, "Failed to restore backup");
            (
                Notification::danger(),
                "Backup restore failed",
                format!("Backup restore (\"{path}\") failed: {error}"),
            )
        }
    };
    // A failed import can leave no users or notifications table to tell the admin through
    let told: laravel::Result<()> = async {
        if let Some(admin) = super::admin().await? {
            notification.title(title).body(message).send_to(admin).await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = told {
        tracing::warn!(error = %error, "Couldn't tell the admin how the backup restore went");
    }
    Ok(())
}

/// The worker's own `migrate --force`, in a process of its own (the migrations run as a command).
async fn migrate() -> laravel::Result<()> {
    let binary = std::env::current_exe()?.to_string_lossy().into_owned();
    let result = Process::new([binary, "migrate".to_owned(), "--force".to_owned()])
        .forever()
        .run()
        .await?;
    if result.failed() {
        let output = format!("{}{}", result.output(), result.error_output());
        return Err(laravel::Error::msg(format!(
            "migrate exited with code {}: {}",
            result.exit_code().unwrap_or(-1),
            super::create::limit(output.trim(), 500),
        )));
    }
    Ok(())
}

/// `backup:restore --backup={path} --reset`.
async fn restore_archive(path: &str) -> laravel::Result<()> {
    let client = crate::config::postgres_client()?;
    let binaries = super::postgres::binary_path()?;
    let archive = crate::support::storage::local_disk().join(path);
    let password = crate::config::editor()
        .backup_archive_password
        .filter(|password| !password.is_empty());
    let scratch = super::storage_path().join("app/backup-restore-temp");
    let label = path.to_owned();

    // Unzip, verify and scan the dumps before anything is dropped
    let (directory, dumps) = laravel::task::spawn_blocking(move || -> laravel::Result<_> {
        std::fs::create_dir_all(&scratch)?;
        let directory = tempfile::Builder::new().prefix("restore-").tempdir_in(&scratch)?;
        let dumps = extract_dumps(&archive, password.as_deref(), directory.path())?;
        if dumps.is_empty() {
            return Err(laravel::Error::msg(format!(
                "The backup \"{label}\" contains no database dumps."
            )));
        }
        for dump in &dumps {
            verify(&dump.path)?;
            if !dump.custom_format {
                MetaCommandScanner::default().scan(BufReader::new(std::fs::File::open(&dump.path)?))?;
            }
        }
        Ok((directory, dumps))
    })
    .await??;
    require_baseline(path, &dumps, binaries.as_deref()).await?;

    reset().await?;
    for dump in &dumps {
        import(dump, &client, binaries.as_deref()).await?;
    }
    drop(directory);

    // `DatabaseHasTables`
    if tables().await?.is_empty() {
        return Err(laravel::Error::msg("Database has no tables after restore."));
    }
    Ok(())
}

/// A dump taken out of the archive, decompressed.
#[derive(Debug)]
struct Dump {
    path: PathBuf,
    /// A `pg_dump --format=custom` archive (`PGDMP`), which `pg_restore` imports.
    custom_format: bool,
}

/// `PendingRestore::getAvailableDbDumps()`: the files directly under `db-dumps/`, safely
/// named, ending `.sql`, `.sql.gz` or `.sql.bz2`, written out decompressed (by their magic
/// number, as `CompressorFactory` picks).
fn extract_dumps(archive: &Path, password: Option<&str>, directory: &Path) -> laravel::Result<Vec<Dump>> {
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(archive)?).map_err(|error| laravel::Error::msg(error.to_string()))?;
    let mut dumps = Vec::new();
    for index in 0..zip.len() {
        let entry = match password {
            Some(password) => zip.by_index_decrypt(index, password.as_bytes()),
            None => zip.by_index(index),
        }
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name().and_then(|name| dump_name(&name)) else {
            continue;
        };
        let target = directory.join(&name);
        let mut input = BufReader::new(entry);
        let magic = input.fill_buf()?.to_vec();
        let mut reader: Box<dyn Read> = if magic.starts_with(&[0x1f, 0x8b]) {
            Box::new(flate2::read::MultiGzDecoder::new(input))
        } else if magic.starts_with(b"BZh") {
            Box::new(bzip2::read::MultiBzDecoder::new(input))
        } else {
            Box::new(input)
        };
        let mut head = Vec::new();
        (&mut reader).take(5).read_to_end(&mut head)?;
        let custom_format = head == b"PGDMP";
        let reader = std::io::Cursor::new(head).chain(reader);
        let mut output = std::io::BufWriter::new(std::fs::File::create(&target)?);
        if custom_format {
            std::io::copy(&mut BufReader::new(reader), &mut output)?;
        } else {
            strip_extension_comments(BufReader::new(reader), &mut output)?;
        }
        output.flush()?;
        dumps.push(Dump {
            path: target,
            custom_format,
        });
    }
    dumps.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(dumps)
}

/// A plain dump without pg_dump's `COMMENT ON EXTENSION` statements, a line at a time. The
/// container's superuser creates the extensions, so the app's role can't comment on them, and
/// `ON_ERROR_STOP` would end the import there, after the reset. COPY data is kept as is.
fn strip_extension_comments(mut reader: impl BufRead, mut writer: impl Write) -> std::io::Result<()> {
    static EXTENSION_COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^COMMENT ON EXTENSION \S+ IS '(?:[^']|'')*';\r?\n?$").expect("valid pattern"));

    let mut in_copy_data = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if in_copy_data {
            in_copy_data = trim_line_end(&line) != b"\\.";
        } else if EXTENSION_COMMENT.is_match(&line) {
            continue;
        } else {
            in_copy_data = COPY_FROM_STDIN.is_match(&line);
        }
        writer.write_all(&line)?;
    }
}

/// The dump's file name when the entry is one: `db-dumps/<name>`.
fn dump_name(entry: &Path) -> Option<String> {
    let mut components = entry.components();
    let directory = components.next()?.as_os_str().to_str()?;
    let name = components.next()?.as_os_str().to_str()?;
    if directory != "db-dumps" || components.next().is_some() {
        return None;
    }
    let safe = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    let dump = [".sql", ".sql.gz", ".sql.bz2"]
        .iter()
        .any(|extension| name.ends_with(extension));
    (safe && dump).then(|| name.to_owned())
}

/// Refuse a backup whose dumps don't record v0.14.0's last migration: one from an older version
/// (or not M3U Editor's), which `migrate` couldn't bring up to date after the reset.
async fn require_baseline(label: &str, dumps: &[Dump], binaries: Option<&Path>) -> laravel::Result<()> {
    for dump in dumps {
        let found = if dump.custom_format {
            migrations_of_custom_dump(&dump.path, binaries)
                .await?
                .contains(crate::app::UPGRADE_BASELINE_MIGRATION)
        } else {
            let path = dump.path.clone();
            laravel::task::spawn_blocking(move || mentions_baseline(BufReader::new(std::fs::File::open(path)?)))
                .await??
        };
        if found {
            return Ok(());
        }
    }
    Err(laravel::Error::msg(format!(
        "The backup \"{label}\" is from a version of M3U Editor older than v0.14.0, which this version can't restore. Restore it on v0.14.9 first, then upgrade, or pick a newer backup."
    )))
}

/// Whether a plain dump mentions the baseline migration (its row in the `migrations` data), read a
/// line at a time and stopping at the first.
fn mentions_baseline(mut reader: impl BufRead) -> laravel::Result<bool> {
    static BASELINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&regex::escape(crate::app::UPGRADE_BASELINE_MIGRATION)).expect("valid pattern"));

    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(false);
        }
        if BASELINE.is_match(&line) {
            return Ok(true);
        }
    }
}

/// A custom-format dump's `migrations` rows, as `pg_restore` writes them out (without a database).
async fn migrations_of_custom_dump(dump: &Path, binaries: Option<&Path>) -> laravel::Result<String> {
    let binary = binaries.map_or_else(
        || "pg_restore".to_owned(),
        |path| path.join("pg_restore").to_string_lossy().into_owned(),
    );
    let result = Process::new([
        binary,
        "--data-only".to_owned(),
        "--table=migrations".to_owned(),
        "--file=-".to_owned(),
        dump.to_string_lossy().into_owned(),
    ])
    .forever()
    .run()
    .await?;
    if result.failed() {
        return Err(laravel::Error::msg(format!(
            "pg_restore couldn't read the dump: {}",
            result.error_output().trim().replace('\n', " ")
        )));
    }
    Ok(result.output().into_owned())
}

/// `VerifyDumpsAction::verifyDump()`: refuse an empty dump, or a small one with no statements,
/// before `--reset` drops the tables it would replace.
fn verify(dump: &Path) -> laravel::Result<()> {
    static STATEMENTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(CREATE\s+TABLE|INSERT\s+INTO|COPY\s+.+\s+FROM\s+stdin)\b").expect("valid pattern")
    });

    let name = dump
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut head = Vec::new();
    std::fs::File::open(dump)?
        .take(BYTES_TO_INSPECT as u64)
        .read_to_end(&mut head)?;
    if head.is_empty() {
        return Err(laravel::Error::msg(format!("The database dump \"{name}\" is empty.")));
    }
    if head.len() < BYTES_TO_INSPECT && !STATEMENTS.is_match(&head) {
        return Err(laravel::Error::msg(format!(
            "The database dump \"{name}\" contains no CREATE TABLE or INSERT statements."
        )));
    }
    Ok(())
}

/// The tables in the connection's schemas (`Schema::getTables()` on the search path).
async fn tables() -> laravel::Result<Vec<String>> {
    // The catalog has no model
    let rows = laravel::db::query!(
        "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname) AS name FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND n.nspname = ANY (current_schemas(false)) \
         AND c.relname <> 'spatial_ref_sys' AND NOT c.relispartition ORDER BY name"
    )
    .select()
    .await?;
    rows.iter().map(|row| row.try_get("name")).collect()
}

/// `ResetDatabaseAction` (`Schema::dropAllTables()`) and `DropPostgresFunctionsAfterBackupReset`:
/// the tables dropped, then the app's own functions (not an extension's), which the dump creates
/// again and `ON_ERROR_STOP` would otherwise stop on.
async fn reset() -> laravel::Result<()> {
    let tables = tables().await?;
    if !tables.is_empty() {
        // DDL over names read from the catalog, quoted there
        laravel::db::default_connection()?
            .query(laravel::db::AssertSqlSafe(format!(
                "DROP TABLE {} CASCADE",
                tables.join(", ")
            )))
            .unprepared()
            .await?;
    }
    // The catalog has no model
    let functions = laravel::db::query!(
        "SELECT p.oid::regprocedure::text AS signature FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace \
         LEFT JOIN pg_depend d ON d.objid = p.oid AND d.deptype = 'e' \
         WHERE n.nspname = current_schema() AND d.objid IS NULL"
    )
    .select()
    .await?;
    for function in functions {
        let signature: String = function.try_get("signature")?;
        // DDL over a signature the catalog wrote
        laravel::db::default_connection()?
            .query(laravel::db::AssertSqlSafe(format!(
                "DROP FUNCTION IF EXISTS {signature} CASCADE"
            )))
            .unprepared()
            .await?;
    }
    Ok(())
}

/// `PostgreSql::getImportCommand()`: `psql` with `ON_ERROR_STOP` (else a failed statement still
/// exits 0), or `pg_restore` for a custom-format dump, with the password in the environment.
async fn import(dump: &Dump, client: &crate::config::PostgresClient, binaries: Option<&Path>) -> laravel::Result<()> {
    // The dump goes into the database the connection is on (a test's own copy, in tests)
    let database: String = laravel::db::query!("SELECT current_database()")
        .scalar()
        .await?
        .unwrap_or_else(|| client.database.clone());
    let binary = if dump.custom_format { "pg_restore" } else { "psql" };
    let binary = binaries.map_or_else(
        || binary.to_owned(),
        |path| path.join(binary).to_string_lossy().into_owned(),
    );
    let mut command = vec![binary, "--no-password".to_owned()];
    if dump.custom_format {
        command.push("--no-owner".into());
        let list = restore_list(&dump.path, binaries).await?;
        command.push(format!("--use-list={}", list.to_string_lossy()));
    } else {
        command.extend(["--set".into(), "ON_ERROR_STOP=1".into()]);
    }
    if !client.host.is_empty() {
        command.push(format!("--host={}", client.host));
    }
    command.push(format!("--port={}", client.port.unwrap_or(5432)));
    if !client.username.is_empty() {
        command.push(format!("--username={}", client.username));
    }
    command.push(format!("--dbname={database}"));
    if !dump.custom_format {
        command.push("--file".into());
    }
    command.push(dump.path.to_string_lossy().into_owned());

    let mut process = Process::new(command).forever().env("PGOPTIONS", "--search_path=public");
    if !client.password.is_empty() {
        process = process.env("PGPASSWORD", client.password.clone());
    }
    let result = process.run().await?;
    if result.failed() {
        let error = result.error_output();
        let reason = if error.trim().is_empty() {
            "no error output".to_owned()
        } else {
            error.trim().replace('\n', " ")
        };
        return Err(laravel::Error::msg(format!(
            "The import process exited with code {}: {reason}",
            result.exit_code().unwrap_or(-1)
        )));
    }
    Ok(())
}

/// A custom-format dump's table of contents without its extension comments (as
/// `strip_extension_comments` leaves them out of a plain dump), for `pg_restore --use-list`.
async fn restore_list(dump: &Path, binaries: Option<&Path>) -> laravel::Result<PathBuf> {
    let binary = binaries.map_or_else(
        || "pg_restore".to_owned(),
        |path| path.join("pg_restore").to_string_lossy().into_owned(),
    );
    let result = Process::new([binary, "--list".to_owned(), dump.to_string_lossy().into_owned()])
        .forever()
        .run()
        .await?;
    if result.failed() {
        return Err(laravel::Error::msg(format!(
            "pg_restore couldn't read the dump: {}",
            result.error_output().trim().replace('\n', " ")
        )));
    }
    let entries: String = result
        .output()
        .lines()
        .filter(|entry| !entry.contains(" COMMENT - EXTENSION "))
        .map(|entry| format!("{entry}\n"))
        .collect();
    let list = dump.with_extension("list");
    laravel::task::spawn_blocking({
        let list = list.clone();
        move || std::fs::write(list, entries)
    })
    .await??;
    Ok(list)
}

/// wnx's `PsqlMetaCommandScanner`: psql runs backslash meta-commands from its input, and `\!`
/// runs a shell command, so a dump is refused when it holds one pg_dump doesn't itself write.
/// String, dollar-quote and comment state carries across lines, and a backslash inside a
/// value, a function body, a comment or COPY data is data.
#[derive(Debug, Default)]
pub(crate) struct MetaCommandScanner {
    in_copy_data: bool,
    in_string: bool,
    string_uses_backslash_escapes: bool,
    dollar_quote_tag: Option<Vec<u8>>,
    block_comment_depth: usize,
}

/// The meta-commands real dumps contain: `\.` ends COPY data, `\connect` comes from
/// `pg_dump --create` and `pg_dumpall`, and pg_dump 18 writes `\restrict` and `\unrestrict`.
const ALLOWED_META_COMMANDS: &[&[u8]] = &[b"\\.", b"\\c", b"\\connect", b"\\restrict", b"\\unrestrict"];

impl MetaCommandScanner {
    /// Read the whole dump, a line at a time.
    pub(crate) fn scan(mut self, mut reader: impl BufRead) -> laravel::Result<()> {
        let mut line = Vec::new();
        let mut number = 0;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            number += 1;
            self.line(&line, number)
                .map_err(|error| laravel::Error::msg(error.to_string()))?;
        }
    }

    fn line(&mut self, line: &[u8], number: usize) -> Result<(), String> {
        if self.in_copy_data {
            if trim_line_end(line) == b"\\." {
                self.in_copy_data = false;
            }
            return Ok(());
        }
        self.consume(line, number)?;
        if self.at_top_level() && COPY_FROM_STDIN.is_match(line) {
            self.in_copy_data = true;
        }
        Ok(())
    }

    fn at_top_level(&self) -> bool {
        !self.in_string && self.dollar_quote_tag.is_none() && self.block_comment_depth == 0
    }

    fn consume(&mut self, line: &[u8], number: usize) -> Result<(), String> {
        let mut index = 0;
        while index < line.len() {
            let char = line[index];
            let next = line.get(index + 1).copied();

            if self.block_comment_depth > 0 {
                if char == b'*' && next == Some(b'/') {
                    self.block_comment_depth -= 1;
                    index += 1;
                } else if char == b'/' && next == Some(b'*') {
                    self.block_comment_depth += 1;
                    index += 1;
                }
            } else if let Some(tag) = &self.dollar_quote_tag {
                if line[index..].starts_with(tag) {
                    index += tag.len() - 1;
                    self.dollar_quote_tag = None;
                }
            } else if self.in_string {
                if self.string_uses_backslash_escapes && char == b'\\' {
                    index += 1;
                } else if char == b'\'' {
                    if next == Some(b'\'') {
                        index += 1;
                    } else {
                        self.in_string = false;
                    }
                }
            } else if char == b'-' && next == Some(b'-') {
                // A -- comment runs to the end of the line, and psql reads no meta-command in one
                return Ok(());
            } else if char == b'\\' {
                // psql reads the rest of the line as the meta-command's arguments
                return guard_against_meta_command(&line[index..], number);
            } else if char == b'/' && next == Some(b'*') {
                self.block_comment_depth = 1;
                index += 1;
            } else if char == b'\'' {
                self.in_string = true;
                self.string_uses_backslash_escapes = index > 0 && matches!(line[index - 1], b'E' | b'e');
            } else if char == b'$'
                && let Some(tag) = dollar_quote_tag(&line[index..])
            {
                index += tag.len() - 1;
                self.dollar_quote_tag = Some(tag);
            }
            index += 1;
        }
        Ok(())
    }
}

/// `rtrim($line, "\r\n")`.
fn trim_line_end(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .rposition(|byte| !matches!(byte, b'\r' | b'\n'))
        .map_or(0, |end| end + 1);
    &line[..end]
}

/// `$$` or `$tag$` at the start of `rest`.
fn dollar_quote_tag(rest: &[u8]) -> Option<Vec<u8>> {
    let identifier_start = |byte: u8| byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80;
    match rest.get(1).copied() {
        Some(b'$') => Some(b"$$".to_vec()),
        Some(first) if identifier_start(first) => {
            let length = rest[2..]
                .iter()
                .take_while(|byte| identifier_start(**byte) || byte.is_ascii_digit())
                .count();
            (rest.get(2 + length) == Some(&b'$')).then(|| rest[..3 + length].to_vec())
        }
        _ => None,
    }
}

/// psql starts a meta-command at any unquoted backslash, not only at a line's start.
fn guard_against_meta_command(rest: &[u8], number: usize) -> Result<(), String> {
    // `^\\\S*`: PCRE's whitespace, vertical tab included
    let length = rest[1..]
        .iter()
        .take_while(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c'))
        .count();
    let meta_command = &rest[..1 + length];
    if ALLOWED_META_COMMANDS.contains(&meta_command) {
        return Ok(());
    }
    Err(format!(
        "The dump contains the psql meta-command `{}` on line {number}. psql runs meta-commands such as `\\!` as shell commands, so the dump is refused.",
        String::from_utf8_lossy(meta_command)
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{MetaCommandScanner, extract_dumps, mentions_baseline, strip_extension_comments};

    #[test]
    fn extracts_only_the_dumps_decrypted_and_decompressed() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("backup.zip");
        let mut gzipped = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzipped.write_all(b"CREATE TABLE b ();").unwrap();
        let gzipped = gzipped.finish().unwrap();
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "secret");
            for (name, contents) in [
                ("db-dumps/a.sql", b"CREATE TABLE a ();".as_slice()),
                ("db-dumps/b.sql.gz", gzipped.as_slice()),
                ("db-dumps/nested/c.sql", b"CREATE TABLE c ();"),
                ("db-dumps/bad name;.sql", b"CREATE TABLE d ();"),
                ("epg/guide.sql", b"CREATE TABLE e ();"),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(contents).unwrap();
            }
            zip.finish().unwrap();
        }

        let out = directory.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let dumps = extract_dumps(&archive, Some("secret"), &out).unwrap();
        let names: Vec<String> = dumps
            .iter()
            .map(|dump| dump.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.sql", "b.sql.gz"]);
        assert_eq!(std::fs::read(&dumps[1].path).unwrap(), b"CREATE TABLE b ();");
        assert!(dumps.iter().all(|dump| !dump.custom_format));

        let out = directory.path().join("wrong");
        std::fs::create_dir(&out).unwrap();
        assert!(extract_dumps(&archive, Some("wrong"), &out).is_err());
    }

    #[test]
    fn finds_the_baseline_migration_in_a_plain_dump() {
        let baseline = crate::app::UPGRADE_BASELINE_MIGRATION;
        let copy = format!("COPY public.migrations (id, migration, batch) FROM stdin;\n1\t{baseline}\t1\n\\.\n");
        assert!(mentions_baseline(copy.as_bytes()).unwrap());
        let insert = format!("INSERT INTO public.migrations VALUES (1, '{baseline}', 1);\n");
        assert!(mentions_baseline(insert.as_bytes()).unwrap());
        let older = "COPY public.migrations (id, migration, batch) FROM stdin;\n1\t2026_09_01_000000_older\t1\n\\.\n";
        assert!(!mentions_baseline(older.as_bytes()).unwrap());
    }

    fn scan(dump: &str) -> Result<(), String> {
        MetaCommandScanner::default()
            .scan(dump.as_bytes())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn passes_what_pg_dump_writes() {
        let dump = "\\restrict abc\n\
            SET client_encoding = 'UTF8';\n\
            CREATE FUNCTION f() RETURNS text AS $body$ SELECT '\\! no' $body$ LANGUAGE sql;\n\
            CREATE FUNCTION g() RETURNS text AS $$\nSELECT 1; \\! not a command\n$$ LANGUAGE sql;\n\
            COMMENT ON TABLE t IS E'it''s \\\\! data';\n\
            /* a /* nested */ \\! comment */ SELECT 1;\n\
            -- \\! a comment\n\
            COPY public.t (a) FROM stdin;\n\
            \\! copy data\n\
            \\.\n\
            \\connect m3ue\n\
            \\unrestrict abc\n";
        assert_eq!(scan(dump), Ok(()));
    }

    #[test]
    fn refuses_an_unquoted_meta_command_anywhere_on_a_line() {
        let error = scan("SELECT 1;\nSELECT 1; \\! touch /tmp/x\n").unwrap_err();
        assert!(
            error.starts_with("The dump contains the psql meta-command `\\!` on line 2."),
            "{error}"
        );

        let error = scan("SELECT 1 /* c */ \\setenv X 1\n").unwrap_err();
        assert!(error.contains("`\\setenv` on line 1"), "{error}");

        // A plain string ends at its quote, so the backslash after it is psql's
        let error = scan("SELECT 'a\\';\\! x\n").unwrap_err();
        assert!(error.contains("`\\!` on line 1"), "{error}");
    }

    #[test]
    fn strips_extension_comments_but_not_copy_data() {
        let dump = "COMMENT ON EXTENSION fuzzystrmatch IS 'determine similarities and distance between strings';\n\
            COMMENT ON EXTENSION \"uuid-ossp\" IS 'generate universally unique identifiers (UUIDs)';\n\
            COMMENT ON EXTENSION pg_trgm IS 'it''s text similarity';\r\n\
            COMMENT ON COLUMN public.epgs.processing_phase IS 'import, cache, or null';\n\
            COPY public.notes (body) FROM stdin;\n\
            COMMENT ON EXTENSION pg_trgm IS 'a note';\n\
            \\.\n\
            CREATE TABLE t ();\n";
        let mut stripped = Vec::new();
        strip_extension_comments(dump.as_bytes(), &mut stripped).unwrap();
        assert_eq!(
            String::from_utf8(stripped).unwrap(),
            "COMMENT ON COLUMN public.epgs.processing_phase IS 'import, cache, or null';\n\
            COPY public.notes (body) FROM stdin;\n\
            COMMENT ON EXTENSION pg_trgm IS 'a note';\n\
            \\.\n\
            CREATE TABLE t ();\n"
        );
    }

    #[test]
    fn passes_an_escaped_quote_after_a_multibyte_character() {
        // wnx's scanner reads the backslash after a byte of 0x80 or more as an escape (for SJIS)
        let dump = "SET client_encoding = 'UTF8';\n\
            COPY public.channels (title) FROM stdin;\n\
            He said\u{2019}\\\\\"Kick\n\
            \\.\n\
            INSERT INTO public.channels VALUES (E'He said\u{2019}\\\\\"Kick');\n\
            INSERT INTO public.channels VALUES ('He said\u{2019}\\\"Kick');\n";
        assert_eq!(scan(dump), Ok(()));
    }

    #[test]
    fn copy_data_ends_at_its_terminator() {
        let error = scan("COPY t (a) FROM stdin;\nrow\n\\.\n\\! after\n").unwrap_err();
        assert!(error.contains("on line 4"), "{error}");
    }

    #[test]
    fn a_copy_inside_a_function_body_starts_no_data() {
        let error = scan("CREATE FUNCTION f() AS $$\nCOPY t FROM stdin;\n$$;\n\\! x\n").unwrap_err();
        assert!(error.contains("on line 4"), "{error}");
    }
}
