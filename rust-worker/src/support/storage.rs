//! The editor's `local` disk (`Storage::disk('local')`), registered in `config/filesystems.rs`.

use std::path::PathBuf;

use laravel::config::filesystems::DiskConfig;

/// The `local` disk's root, for code that needs a real path (SQLite stores, native readers).
pub fn local_disk() -> PathBuf {
    match laravel::config().filesystems.disks.get("local") {
        Some(DiskConfig::Local(disk)) => disk.root.clone(),
        _ => PathBuf::from(crate::config::filesystems::DEFAULT_STORAGE_PATH)
            .join("app")
            .join("private"),
    }
}
