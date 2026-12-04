use laravel::config::filesystems::{Filesystems, LocalDisk};
use laravel::config::{self, Env};

/// The editor's `storage_path()` (`STORAGE_PATH`, else the container's).
pub const DEFAULT_STORAGE_PATH: &str = "/var/www/html/storage";

/// The `local` disk is the editor's `Storage::disk('local')` (`storage_path('app/private')`),
/// which both apps read and write.
#[config::section]
fn filesystems(env: &Env) -> Filesystems {
    let mut filesystems = Filesystems::from_env(env);
    let storage: String = env
        .get::<String>("STORAGE_PATH")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| DEFAULT_STORAGE_PATH.into());
    filesystems.add_disk(
        "local",
        LocalDisk::new(std::path::Path::new(&storage).join("app").join("private")),
    );

    filesystems
}
