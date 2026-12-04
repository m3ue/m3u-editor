//! The editor's storage directory (`storage_path()`) and its `local` disk.

use std::path::PathBuf;

/// `storage_path()`: `STORAGE_PATH`, else the container's `/var/www/html/storage`.
pub fn storage_path() -> PathBuf {
    std::env::var("STORAGE_PATH")
        .ok()
        .filter(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from("/var/www/html/storage"), PathBuf::from)
}

/// The root of `Storage::disk('local')` (`storage_path('app/private')`).
pub fn local_disk() -> PathBuf {
    storage_path().join("app").join("private")
}
