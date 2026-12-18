use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::config::{self, Env};
use std::path::PathBuf;

/// The editor's `storage_path()`: `STORAGE_PATH`, else `storage` in the base path
/// (`APP_BASE_PATH`, else the directory the app starts from), as a `laravel new` app's is. The
/// container sets `STORAGE_PATH`, as it starts the app from another directory (`docker/app.sh`).
pub fn storage_path(storage: Option<String>, base: Option<String>) -> PathBuf {
    if let Some(storage) = storage.filter(|path| !path.is_empty()) {
        return PathBuf::from(storage);
    }
    let base = PathBuf::from(base.filter(|path| !path.is_empty()).unwrap_or_else(|| ".".into()));
    std::path::absolute(&base).unwrap_or(base).join("storage")
}

/// The editor's local disks (`config/filesystems.php`), which both apps read and write: `local`
/// (`storage_path('app/private')`), `app`, `public`, and the DVR and cache disks with their
/// own roots when set.
#[config::section]
fn filesystems(env: &Env) -> Filesystems {
    let mut filesystems = Filesystems::from_env(env);
    let storage = storage_path(env.get::<String>("STORAGE_PATH"), env.get::<String>("APP_BASE_PATH"));
    let app = storage.join("app");
    let private = app.join("private");
    let root = |name: &str, default: PathBuf| {
        env.get::<String>(name)
            .filter(|path| !path.is_empty())
            .map_or(default, PathBuf::from)
    };
    filesystems.add_disk("dvr", LocalDisk::new(root("DVR_STORAGE_PATH", private.join("dvr"))));
    filesystems.add_disk(
        "cache",
        LocalDisk::new(root("CACHE_STORAGE_PATH", private.join("cache"))),
    );
    filesystems.add_disk("public", LocalDisk::new(app.join("public")));
    filesystems.add_disk("local", LocalDisk::new(private));
    filesystems.add_disk("app", LocalDisk::new(app));

    filesystems
}
