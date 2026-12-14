use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::config::{self, Env};
use std::path::{Path, PathBuf};

/// The editor's `storage_path()` (`STORAGE_PATH`, else the container's).
pub const DEFAULT_STORAGE_PATH: &str = "/var/www/html/storage";

/// The editor's local disks (`config/filesystems.php`), which both apps read and write: `local`
/// (`storage_path('app/private')`), `app`, `public`, and the DVR and cache disks with their
/// own roots when set.
#[config::section]
fn filesystems(env: &Env) -> Filesystems {
    let mut filesystems = Filesystems::from_env(env);
    let storage: String = env
        .get::<String>("STORAGE_PATH")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| DEFAULT_STORAGE_PATH.into());
    let app = Path::new(&storage).join("app");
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
