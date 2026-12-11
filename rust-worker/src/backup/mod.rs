//! The editor's backups (`config/backup.php` over spatie/laravel-backup, and the Filament
//! Spatie backup plugin's list): the database dumped, and the uploaded playlist and EPG files
//! when asked, zipped to the `local` disk under `m3u-editor-backups/`. Restoring one
//! (wnx/laravel-backup-restore) is in [`restore`].

mod create;
mod postgres;
mod prune;
pub mod restore;

use std::sync::Arc;

use laravel::time::Timestamp;
use spatie_backup::commands::BackupManager;
use spatie_backup::config::{DumpFilenameBase, Encryption};
use spatie_backup::database::DbDumperFactory;
use spatie_backup::{BackupDestination, Config, Storage};

use crate::models::User;
use crate::support::settings::GeneralSettings;

pub use create::create;
pub use prune::prune;

/// `app:run-scheduled-backups`, every minute from the scheduler: when automatic backups are on
/// and their schedule is due this minute (in the editor's timezone), a database backup is
/// queued, which prunes to the limits once it exists. Returns whether it queued one.
pub async fn queue_scheduled() -> laravel::Result<bool> {
    let settings = GeneralSettings::load().await?;
    if !settings.bool("auto_backup_database", false) {
        return Ok(false);
    }
    let schedule = settings.string("auto_backup_database_schedule").unwrap_or_default();
    if !crate::support::cron::is_due(&schedule, &settings.timezone(), laravel::now().timestamp()) {
        return Ok(false);
    }
    let limit = |name: &str, default: i64| settings.value(name).map_or(default, crate::support::json::int);
    crate::jobs::CreateBackup {
        include_files: false,
        prune: Some(crate::jobs::BackupPrune {
            max_backups: limit("auto_backup_database_max_backups", 5),
            delete_after_days: limit("auto_backup_database_delete_after_days", 0),
        }),
    }
    .dispatch()
    .await?;
    Ok(true)
}

/// `backup.backup.name`: the archives' directory on each disk.
pub const NAME: &str = "m3u-editor-backups";

/// `backup.backup.destination.disks`.
pub const DISKS: &[&str] = &["local"];

/// An archive on a disk, as the backup list shows it (`getBackupDestinationData()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub disk: String,
    pub path: String,
    pub date: Timestamp,
    pub size: u64,
}

/// The editor's timezone (the one `SeedTimezone` gives every job), which names the archives
/// and dates them.
async fn timezone() -> laravel::Result<chrono_tz::Tz> {
    let name = GeneralSettings::load().await?.timezone_name();
    Ok(name.parse().unwrap_or(chrono_tz::UTC))
}

/// `config/backup.php`, over the package's defaults.
async fn config() -> laravel::Result<Config> {
    let editor = crate::config::editor();
    let private = crate::support::storage::local_disk();
    let mut config = Config::default();
    let backup = &mut config.backup;
    backup.name = NAME.into();
    backup.source.files.include = vec![private.join("epg"), private.join("playlist")];
    backup.source.files.exclude = Vec::new();
    backup.source.files.follow_links = true;
    backup.source.files.ignore_unreadable_directories = false;
    backup.source.files.relative_path = None;
    // The default connection
    backup.source.databases = None;
    backup.database_dump_compressor = None;
    backup.database_dump_file_timestamp_format = None;
    backup.database_dump_filename_base = DumpFilenameBase::Database;
    backup.database_dump_file_extension = String::new();
    backup.destination.disks = DISKS.iter().map(|disk| (*disk).to_owned()).collect();
    backup.destination.filename_prefix = String::new();
    backup.destination.compression_level = 9;
    backup.temporary_directory = storage_path().join("app/backup-temp");
    backup.password = editor.backup_archive_password.filter(|password| !password.is_empty());
    backup.encryption = Encryption::Default;
    backup.tries = 1;
    backup.retry_delay = 0;
    backup.timezone = timezone().await?.name().to_owned();
    // Every notification is off: the jobs tell the admin themselves
    for channels in config.notifications.notifications.values_mut() {
        channels.clear();
    }
    config.monitor_backups.clear();
    Ok(config)
}

/// The package's manager over the editor's config, disks and database, with the dump's
/// PostgreSQL client chosen by `PG_CLIENT_VERSION`.
async fn manager(dump_binary_path: Option<std::path::PathBuf>) -> laravel::Result<BackupManager> {
    let mut manager = BackupManager::new(config().await?, Storage::from_framework());
    manager.dumpers = DbDumperFactory::from_framework().map_err(error)?;
    // The catalog has no model
    let database: String = laravel::db::query!("SELECT current_database()")
        .scalar()
        .await?
        .unwrap_or_default();
    manager.lifecycle = Arc::new(postgres::DumpBinary {
        binary_path: dump_binary_path,
        database,
    });
    Ok(manager)
}

fn error(error: spatie_backup::Error) -> laravel::Error {
    laravel::Error::msg(error.to_string())
}

/// Every archive on the backup disks, newest first.
pub async fn list() -> laravel::Result<Vec<Entry>> {
    let storage = Storage::from_framework();
    let timezone = timezone().await?;
    let mut entries = Vec::new();
    for disk in DISKS {
        let destination = BackupDestination::create(*disk, NAME).map_err(error)?;
        for backup in destination.backups(&storage, timezone).await.map_err(error)?.iter() {
            entries.push(Entry {
                disk: (*disk).to_owned(),
                path: backup.path.clone(),
                date: Timestamp::from_second(backup.date.timestamp())
                    .map_err(|error| laravel::Error::msg(error.to_string()))?,
                size: backup.size_in_bytes,
            });
        }
    }
    entries.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.path.cmp(&a.path)));
    Ok(entries)
}

/// Delete an archive the list shows. `false` when there's no such archive.
pub async fn delete(disk: &str, path: &str) -> laravel::Result<bool> {
    let found = list()
        .await?
        .into_iter()
        .any(|entry| entry.disk == disk && entry.path == path);
    if found {
        laravel::storage::disk(disk)?.delete(path).await?;
    }
    Ok(found)
}

/// The editor's `storage_path()`: two up from the `local` disk (`storage/app/private`).
pub(crate) fn storage_path() -> std::path::PathBuf {
    let private = crate::support::storage::local_disk();
    private
        .parent()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .unwrap_or(private)
}

/// `User::where('is_admin', true)->first()`: who hears how backups went.
async fn admin() -> laravel::Result<Option<i64>> {
    User::query()
        .filter(User::is_admin.eq(true))
        .order_by(User::id.asc())
        .value(User::id)
        .await
}
