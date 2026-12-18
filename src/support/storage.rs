//! The editor's local disks (`Storage::disk(...)`), registered in `config/filesystems.rs`.

use std::path::PathBuf;

use laravel::config::Config;
use laravel::config::filesystems::DiskConfig;

/// The `local` disk's root, for code that needs a real path (SQLite stores, native readers).
pub fn local_disk() -> PathBuf {
    local_disk_in(&laravel::config())
}

/// [`local_disk`] in a configuration (one still being built, in `app.rs`).
pub fn local_disk_in(config: &Config) -> PathBuf {
    match config.filesystems.disks.get("local") {
        Some(DiskConfig::Local(disk)) => disk.root.clone(),
        _ => crate::config::filesystems::storage_path(None, Some(config.app.base_path.to_string_lossy().into_owned()))
            .join("app")
            .join("private"),
    }
}

/// A local disk's root, for code that needs a real path; `None` for a disk the worker can't
/// reach (such as `s3`).
pub fn disk_root(disk: &str) -> Option<PathBuf> {
    match laravel::config().filesystems.disks.get(disk) {
        Some(DiskConfig::Local(disk)) => Some(disk.root.clone()),
        _ => None,
    }
}
