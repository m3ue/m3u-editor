use std::{fmt, io};

use crate::Error;

/// The error for a file that doesn't exist on its disk. When a handler returns it, it is reported
/// as a server error, because a file that the application expects is usually one it stored itself.
///
/// Match it with `error.is::<NotFound>()` to handle a missing file, such as by returning a `404`
/// for a file that the request named. Read the path with [`path`](Self::path).
///
/// ```no_run
/// use laravel::storage::{self, NotFound};
///
/// # async fn example() -> laravel::Result<()> {
/// let settings = match storage::get("settings.json").await {
///     Err(error) if error.is::<NotFound>() => None,
///     read => Some(read?),
/// };
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct NotFound {
    path: String,
}

impl NotFound {
    /// The file's path on its disk.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the file `{}` doesn't exist", self.path.escape_debug())
    }
}

impl std::error::Error for NotFound {}

/// The error for a path that can't name a file on a disk, such as a path with a `..` segment.
/// When a handler returns it, it is reported as a server error. Match it with
/// `error.is::<InvalidPath>()`.
#[derive(Debug)]
pub struct InvalidPath {
    path: String,
    reason: String,
}

impl InvalidPath {
    /// The path exactly as it was given.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Why the path is invalid.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for InvalidPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the storage path `{}` is invalid: {}",
            self.path.escape_debug(),
            self.reason
        )
    }
}

impl std::error::Error for InvalidPath {}

/// The error for a file larger than the limit of a read into memory, such as the 8 MiB limit of
/// [`Disk::get`](super::Disk::get). Match it with `error.is::<TooLarge>()`, and read larger files
/// with [`Disk::read_stream`](super::Disk::read_stream).
#[derive(Debug)]
pub struct TooLarge {
    limit: u64,
}

impl TooLarge {
    /// The read's limit, in bytes.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }
}

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the stored file is larger than the {}-byte read limit", self.limit)
    }
}

impl std::error::Error for TooLarge {}

/// The error when [`Disk::delete_many`](super::Disk::delete_many) or
/// [`Disk::delete_directory`](super::Disk::delete_directory) can't delete some of the files. Match
/// it with `error.downcast_ref::<DeleteFailed>()`, and read the paths that are left with
/// [`failures`](Self::failures).
#[derive(Debug)]
pub struct DeleteFailed {
    failures: Vec<(String, Error)>,
}

impl DeleteFailed {
    /// The path of each file that couldn't be deleted, with the reason.
    #[must_use]
    pub fn failures(&self) -> &[(String, Error)] {
        &self.failures
    }
}

impl fmt::Display for DeleteFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of the files couldn't be deleted", self.failures.len())?;
        if let Some((path, error)) = self.failures.first() {
            write!(f, ", including `{}`: {error:#}", path.escape_debug())?;
        }
        Ok(())
    }
}

impl std::error::Error for DeleteFailed {}

#[track_caller]
pub(crate) fn delete_failed(failures: Vec<(String, Error)>) -> Error {
    Error::new(500, DeleteFailed { failures })
}

#[track_caller]
pub(crate) fn not_found(path: &str) -> Error {
    Error::new(500, NotFound { path: path.to_owned() })
}

#[track_caller]
pub(crate) fn invalid_path(path: &str, reason: impl Into<String>) -> Error {
    Error::new(
        500,
        InvalidPath {
            path: path.to_owned(),
            reason: reason.into(),
        },
    )
}

#[track_caller]
pub(crate) fn too_large(limit: u64) -> Error {
    Error::new(500, TooLarge { limit })
}

#[track_caller]
pub(crate) fn unknown_disk(name: &str) -> Error {
    crate::error::fail(format!("disk `{}` isn't defined", name.escape_debug()))
}

#[track_caller]
pub(crate) fn config(reason: impl fmt::Display) -> Error {
    crate::error::fail(format!("the disk configuration is invalid: {reason}"))
}

#[track_caller]
pub(crate) fn unsupported(operation: impl fmt::Display) -> Error {
    crate::error::fail(format!("unsupported storage operation: {operation}"))
}

/// Converts an I/O error on a file into an error, or into [`NotFound`] when the file doesn't
/// exist.
#[track_caller]
pub(crate) fn io(path: &str, error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::NotFound {
        return not_found(path);
    }

    error.into()
}
