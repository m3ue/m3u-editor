//! `PostgresDumpBinaryResolver`: the PostgreSQL client tools matching `PG_CLIENT_VERSION`.
//!
//! pg_dump refuses to dump a server newer than itself, so an external Postgres running a newer
//! major than the bundled client breaks backups. The image ships several client versions side
//! by side (`/usr/libexec/postgresqlNN`). The server version is never detected: the variable
//! must be set when the external server's major differs from the bundled default.

use std::path::{Path, PathBuf};

/// Where the image installs its client versions.
const CLIENT_ROOT: &str = "/usr/libexec";

/// `configure()`: the directory of the client tools `PG_CLIENT_VERSION` asks for, `None` to
/// keep the ones on the `PATH`. An error when no installed client is new enough.
pub fn binary_path() -> laravel::Result<Option<PathBuf>> {
    let requested = crate::config::editor()
        .pg_client_version
        .filter(|version| !version.trim().is_empty());
    let Some(requested) = requested else {
        return Ok(None);
    };
    let version = crate::support::numbers::int(&requested);
    match resolve(Path::new(CLIENT_ROOT), version) {
        Some(directory) => Ok(Some(directory)),
        None => Err(laravel::Error::msg(format!(
            "No PostgreSQL client tools installed for PG_CLIENT_VERSION={requested}"
        ))),
    }
}

/// `resolveBinaryPath()`: an exact match if installed, else the oldest newer client (pg_dump
/// dumps older servers, never newer ones). Only directories with both `pg_dump` and `psql`.
pub fn resolve(root: &Path, version: i64) -> Option<PathBuf> {
    let mut installed: Vec<(i64, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let major = name.strip_prefix("postgresql")?;
            if major.is_empty() || !major.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let path = entry.path();
            (path.is_dir() && executable(&path.join("pg_dump")) && executable(&path.join("psql")))
                .then(|| (crate::support::numbers::int(major), path))
        })
        .filter(|(major, _)| *major >= version)
        .collect();
    installed.sort_by_key(|(major, _)| *major);
    installed.into_iter().next().map(|(_, path)| path)
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The backup's dump hook: pg_dump from the resolved client directory, of the database the
/// connection is on (`current_database()`, which a test's own copy of the database is).
pub struct DumpBinary {
    pub binary_path: Option<PathBuf>,
    pub database: String,
}

impl spatie_backup::Lifecycle for DumpBinary {
    fn dumping_database(
        &self,
        _connection: &str,
        dumper: &mut spatie_db_dumper::DbDumper,
    ) -> spatie_backup::Result<()> {
        let mut configured = dumper.clone().set_db_name(&self.database);
        if let Some(path) = &self.binary_path {
            configured = configured.set_dump_binary_path(path);
        }
        *dumper = configured;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(root: &Path, major: u32, complete: bool) {
        use std::os::unix::fs::PermissionsExt;
        let directory = root.join(format!("postgresql{major}"));
        std::fs::create_dir_all(&directory).unwrap();
        let tools: &[&str] = if complete { &["pg_dump", "psql"] } else { &["pg_dump"] };
        for tool in tools {
            let path = directory.join(tool);
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn picks_the_exact_client_else_the_oldest_newer_one() {
        let root = tempfile::tempdir().unwrap();
        client(root.path(), 15, true);
        client(root.path(), 17, true);
        client(root.path(), 18, true);
        client(root.path(), 16, false);

        assert_eq!(resolve(root.path(), 17), Some(root.path().join("postgresql17")));
        // 16 has no psql, so the next newer client
        assert_eq!(resolve(root.path(), 16), Some(root.path().join("postgresql17")));
        assert_eq!(resolve(root.path(), 14), Some(root.path().join("postgresql15")));
        assert_eq!(resolve(root.path(), 19), None);
    }
}
