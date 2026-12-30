//! `laravel::storage`, which the `laravel-rust` package documents.

mod bucket;
mod disk;
mod error;
mod laravel_cloud;
mod local;
#[cfg(feature = "s3")]
mod s3;
mod testing;
mod upload;
#[doc(hidden)]
pub mod web;

use self::disk::{Backend, Store};
pub use self::disk::{ByteStream, Contents, Disk, EntryStream, Metadata, ReadFile};
pub use self::error::{DeleteFailed, InvalidPath, NotFound, TooLarge};
use self::local::{Fake, Local};
#[cfg(feature = "s3")]
pub use self::s3::S3Bucket;
pub use self::testing::{FakeDisk, fake};
pub use self::web::{FileResponse, SignedRequest};
use crate::{
    Result,
    config::filesystems::{DiskConfig, Filesystems},
    container::Inject,
    error::ErrorInternals as _,
};
/// The [aws-sdk-s3](https://docs.rs/aws-sdk-s3) crate, for building requests to send with an
/// [`S3Bucket`]'s client. Needs the `s3` feature.
#[cfg(feature = "s3")]
pub use aws_sdk_s3;
/// The contents of a file, as [`get`] and [`Disk::get`] return them. `Bytes` is a cheaply cloned,
/// reference-counted byte buffer that dereferences to `[u8]`.
pub use bytes::Bytes;
use std::{
    collections::BTreeMap,
    panic::Location,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// The application's disks, by name. Looking up a disk checks its configuration but opens no
/// connection.
///
/// Resolve the manager with [`manager`] or inject it with `Inject<StorageManager>`.
#[derive(Debug)]
pub struct StorageManager {
    config: Filesystems,
    base_path: PathBuf,
    registry: Mutex<Registry>,
}

#[derive(Debug, Default)]
struct Registry {
    disks: BTreeMap<String, Disk>,
    resolved: bool,
}

impl StorageManager {
    /// Creates a manager for the disks in `config`. A local disk's relative root resolves against
    /// `base_path`.
    pub fn new(config: &Filesystems, base_path: &Path) -> Self {
        Self {
            config: config.clone(),
            base_path: base_path.into(),
            registry: Mutex::new(Registry::default()),
        }
    }

    /// Returns the disk with this name. The first lookup creates the disk, and later lookups
    /// share it. A lookup never connects to a bucket or touches the disk's root directory.
    ///
    /// # Errors
    ///
    /// Fails when no disk has the name, or when the disk's configuration is invalid, such as an
    /// S3 disk without a bucket or without the `s3` feature. Also fails when a read-through disk
    /// reads through itself.
    #[track_caller]
    pub fn disk(&self, name: &str) -> Result<Disk> {
        let caller = Location::caller();
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.resolved = true;
        self.resolve(name, &mut registry.disks, &mut Vec::new())
            .map_err(|error| error.returned_at(caller))
    }

    fn resolve(&self, name: &str, disks: &mut BTreeMap<String, Disk>, visiting: &mut Vec<String>) -> Result<Disk> {
        if let Some(disk) = disks.get(name) {
            return Ok(disk.clone());
        }
        if visiting.iter().any(|n| n == name) {
            return Err(error::config(format!(
                "read-through disk `{name}` reads through itself"
            )));
        }
        let config = self.config.disks.get(name).ok_or_else(|| error::unknown_disk(name))?;

        visiting.push(name.into());
        let disk = self.open(config, |name| self.resolve(name, disks, visiting))?;
        visiting.pop();

        disks.insert(name.into(), disk.clone());
        Ok(disk)
    }

    /// Returns the default disk, which `config.filesystems.default` names.
    ///
    /// # Errors
    ///
    /// Fails when [`disk`](Self::disk) fails for that name.
    #[track_caller]
    pub fn default_disk(&self) -> Result<Disk> {
        self.disk(&self.config.default)
    }

    pub(crate) fn owns_mount(&self, store: &Store, path: &str) -> bool {
        let Some((name, _)) = web::mounted_disk(&self.config, path) else {
            return false;
        };
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry
            .disks
            .get(name)
            .is_some_and(|registered| {
                matches!((&*registered.0, store), (Backend::Store(Store::Local(a)), Store::Local(b)) if Arc::ptr_eq(a, b))
            })
    }

    /// Creates a disk from `config` without naming it. A read-through configuration's primary and
    /// fallback must name defined disks. The new disk has no mount, so a local disk built this way
    /// can't generate URLs.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is invalid or names a disk that isn't defined.
    #[track_caller]
    pub fn build(&self, config: impl Into<DiskConfig>) -> Result<Disk> {
        let caller = Location::caller();

        self.open(&config.into(), |name| self.disk(name))
            .map_err(|error| error.returned_at(caller))
    }

    fn open(&self, config: &DiskConfig, mut named: impl FnMut(&str) -> Result<Disk>) -> Result<Disk> {
        let backend = match config {
            DiskConfig::Local(config) => {
                if config.root.as_os_str().is_empty() {
                    return Err(error::config("the local disk's root is empty"));
                }
                Backend::Store(Store::Local(Arc::new(Local::new(
                    self.base_path.join(&config.root),
                    config,
                ))))
            }
            DiskConfig::S3(config) => {
                if config.bucket.is_empty() || config.region.is_empty() {
                    return Err(error::config("S3 disks need a bucket and a region"));
                }
                require_http_urls("S3", [&config.endpoint, &config.public_url].into_iter().flatten())?;
                #[cfg(feature = "s3")]
                {
                    Backend::Store(Store::S3(s3::S3::new(config.clone())?))
                }
                #[cfg(not(feature = "s3"))]
                {
                    return Err(error::unsupported("enable the `s3` feature to use S3 disks"));
                }
            }
            DiskConfig::LaravelCloud(config) => {
                if config.bucket.is_empty() {
                    return Err(error::config("Laravel Cloud disks need a bucket"));
                }
                require_http_urls(
                    "Laravel Cloud",
                    std::iter::once(&config.endpoint).chain(&config.public_url),
                )?;
                Backend::Store(Store::LaravelCloud(laravel_cloud::LaravelCloud::new(config.clone())))
            }
            DiskConfig::ReadThrough(config) => Backend::ReadThrough {
                primary: named(&config.primary)?,
                fallback: named(&config.fallback)?,
                promotion: config.promotion,
            },
        };
        Ok(Disk(Arc::new(backend)))
    }

    /// Replaces a disk with an empty local disk in a temporary directory, for tests. The directory
    /// is deleted once the last handle to the fake is dropped.
    ///
    /// Install fakes before the application resolves any disk, because existing handles to the
    /// real disk aren't replaced. A fake of a local disk keeps the disk's mount and visibility. A
    /// fake of a disk without a mount, such as an S3 disk, generates unsigned application URLs
    /// under the disk's name.
    ///
    /// # Errors
    ///
    /// Fails when any disk has been resolved, when no disk has the name, or when the temporary
    /// directory can't be created.
    pub fn fake(&self, name: &str) -> Result<FakeDisk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.resolved {
            return Err(error::unsupported("install storage fakes before resolving disks"));
        }
        let config = match self.config.disks.get(name) {
            Some(DiskConfig::Local(config)) => Some(config),
            Some(_) => None,
            None => return Err(error::unknown_disk(name)),
        };
        let local = Local::fake(Fake::new(name)?, config);
        let disk = Disk(Arc::new(Backend::Store(Store::Local(Arc::new(local)))));
        registry.disks.insert(name.into(), disk.clone());
        Ok(FakeDisk(disk))
    }
}

/// Fails unless every one of a disk's URLs is an HTTP or HTTPS URL with a host.
fn require_http_urls<'a>(driver: &str, urls: impl IntoIterator<Item = &'a String>) -> Result<()> {
    for url in urls {
        let parsed = url::Url::parse(url)
            .map_err(|parse| error::config(format!("the {driver} URL `{url}` isn't valid: {parse}")))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(error::config(format!(
                "the {driver} URL `{url}` isn't an HTTP or HTTPS URL"
            )));
        }
    }

    Ok(())
}

/// Resolves the application's storage manager from the application context.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn manager() -> Inject<StorageManager> {
    crate::container::built("laravel::storage::manager()")
}

/// Returns the disk with this name, from the application context, as
/// [`StorageManager::disk`] does.
///
/// # Errors
///
/// Fails when no disk has the name or the disk's configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn disk(name: &str) -> Result<Disk> {
    manager().disk(name)
}

/// Returns the default disk, from the application context, as
/// [`StorageManager::default_disk`] does.
///
/// # Errors
///
/// Fails when the default disk isn't defined or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn default_disk() -> Result<Disk> {
    manager().default_disk()
}

/// Creates a disk from `config` without naming it, as [`StorageManager::build`] does.
///
/// # Errors
///
/// Fails when the configuration is invalid or names a disk that isn't defined.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn build(config: impl Into<DiskConfig>) -> Result<Disk> {
    manager().build(config)
}

macro_rules! default_disk_operation {
    ($( $(#[$meta:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $output:ty; )*) => { $(
        $(#[$meta])*
        ///
        /// # Errors
        ///
        /// Fails when the default disk can't be resolved, or when the [`Disk`] method of the same
        /// name fails.
        ///
        /// # Panics
        ///
        /// Panics outside an application context.
        #[track_caller]
        pub fn $name($($arg: $ty),*) -> impl Future<Output = $output> {
            let disk = default_disk();

            crate::error::returned_here(async move { disk?.$name($($arg),*).await })
        }
    )* };
}

default_disk_operation! {
    /// Writes `contents` to `path` on the default disk, replacing any file there. See [`Disk::put`].
    fn put(path: &str, contents: impl Contents) -> Result<()>;
    /// Reads a file of up to 8 MiB from the default disk. See [`Disk::get`].
    fn get(path: &str) -> Result<bytes::Bytes>;
    /// Reads a file of up to `limit` bytes from the default disk. See [`Disk::get_with_limit`].
    fn get_with_limit(path: &str, limit: u64) -> Result<bytes::Bytes>;
    /// Opens a file on the default disk for streaming. See [`Disk::read_stream`].
    fn read_stream(path: &str) -> Result<ReadFile>;
    /// Whether a file exists on the default disk. See [`Disk::exists`].
    fn exists(path: &str) -> Result<bool>;
    /// Whether a file is missing from the default disk. See [`Disk::missing`].
    fn missing(path: &str) -> Result<bool>;
    /// Deletes a file from the default disk. See [`Disk::delete`].
    fn delete(path: &str) -> Result<()>;
    /// Deletes several files from the default disk. See [`Disk::delete_many`].
    fn delete_many(paths: impl IntoIterator<Item: AsRef<str>>) -> Result<()>;
    /// A file's size, MIME type, and modification time on the default disk. See [`Disk::metadata`].
    fn metadata(path: &str) -> Result<Metadata>;
    /// A file's size in bytes on the default disk. See [`Disk::size`].
    fn size(path: &str) -> Result<u64>;
    /// When a file on the default disk was last modified. See [`Disk::last_modified`].
    fn last_modified(path: &str) -> Result<Option<std::time::SystemTime>>;
    /// A file's MIME type on the default disk. See [`Disk::mime_type`].
    fn mime_type(path: &str) -> Result<Option<String>>;
    /// Copies a file to `destination` on the default disk. See [`Disk::copy`].
    fn copy(path: &str, destination: &str) -> Result<()>;
    /// Moves a file to `destination` on the default disk. See [`Disk::move_to`].
    fn move_to(path: &str, destination: &str) -> Result<()>;
    /// Creates a directory on the default disk. See [`Disk::make_directory`].
    fn make_directory(path: &str) -> Result<()>;
    /// Whether a directory exists on the default disk. See [`Disk::directory_exists`].
    fn directory_exists(path: &str) -> Result<bool>;
    /// Deletes a directory and everything in it from the default disk. See [`Disk::delete_directory`].
    fn delete_directory(path: &str) -> Result<()>;
    /// Stores an upload in `directory` on the default disk under a random name, and returns its path.
    /// See [`Disk::put_file`].
    fn put_file(directory: &str, file: &crate::http::UploadedFile) -> Result<String>;
    /// Stores an upload as `directory/name` on the default disk, and returns its path. See
    /// [`Disk::put_file_as`].
    fn put_file_as(directory: &str, file: &crate::http::UploadedFile, name: &str) -> Result<String>;
    /// A public URL for a file on the default disk. See [`Disk::url`].
    fn url(path: &str) -> Result<String>;
    /// A URL that downloads a file from the default disk until `expiration`. See [`Disk::temporary_url`].
    fn temporary_url(path: &str, expiration: impl Into<crate::time::Moment>) -> Result<String>;
    /// A signed request that uploads a file to the default disk until `expiration`. See
    /// [`Disk::temporary_upload_url`].
    fn temporary_upload_url(path: &str, expiration: impl Into<crate::time::Moment>) -> Result<SignedRequest>;
    /// Requires a `Content-Type` header on the upload. See [`Disk::temporary_upload_url_with_type`].
    fn temporary_upload_url_with_type(path: &str, expiration: impl Into<crate::time::Moment>, content_type: &str) -> Result<SignedRequest>;
}

/// Writes a stream to `path` on the default disk. See [`Disk::write_stream`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved, or when [`Disk::write_stream`] fails.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn write_stream<S, E>(path: &str, stream: S) -> impl Future<Output = Result<()>> + Send
where
    S: crate::stream::Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
    E: Into<crate::Error> + 'static,
{
    let disk = default_disk();

    crate::error::returned_here(async move { disk?.write_stream(path, stream).await })
}

macro_rules! default_disk_listing {
    ($( $(#[$meta:meta])* fn $name:ident; )*) => { $(
        $(#[$meta])*
        ///
        /// # Errors
        ///
        /// Fails when the default disk can't be resolved. The stream yields invalid-path and
        /// listing errors as items.
        ///
        /// # Panics
        ///
        /// Panics outside an application context.
        #[track_caller]
        pub fn $name(path: &str) -> Result<EntryStream> {
            Ok(default_disk()?.$name(path))
        }
    )* };
}

default_disk_listing! {
    /// The files directly in a directory on the default disk. See [`Disk::files`].
    fn files;
    /// The files in a directory and its subdirectories on the default disk. See [`Disk::all_files`].
    fn all_files;
    /// The directories directly in a directory on the default disk. See [`Disk::directories`].
    fn directories;
    /// The directories in a directory and its subdirectories on the default disk. See
    /// [`Disk::all_directories`].
    fn all_directories;
}

/// Returns a response that sends a file on the default disk as a download. See
/// [`Disk::download`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved or the path is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn download(path: &str) -> Result<FileResponse> {
    default_disk()?.download(path)
}

/// Returns a response that shows a file on the default disk in the browser. See
/// [`Disk::response`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved or the path is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn response(path: &str) -> Result<FileResponse> {
    default_disk()?.response(path)
}

/// The filesystem path of `path` on the default disk, when it's a local disk. See
/// [`Disk::path`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved or the path is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn path(path: &str) -> Result<Option<PathBuf>> {
    default_disk()?.path(path)
}

/// Reads a JSON file of up to 8 MiB on the default disk as a `T`. See [`Disk::json`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved, when the file can't be read, or when the file
/// isn't JSON that matches `T`.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn json<T: serde::de::DeserializeOwned>(path: &str) -> impl Future<Output = Result<T>> + Send {
    let disk = default_disk();

    crate::error::returned_here(async move { disk?.json(path).await })
}
