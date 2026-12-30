use std::{collections::HashSet, fmt, path::PathBuf, pin::Pin, sync::Arc, time::SystemTime};

use bytes::{Bytes, BytesMut};
use futures_util::future::BoxFuture;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::{NotFound, bucket::Bucket as _, error, local::Local};
use crate::config::filesystems::Promotion;
use crate::stream::{Stream, StreamExt, TryStreamExt};
use crate::{Error, Result};

/// A stream of a file's contents, in chunks. When the read fails partway, the stream yields an
/// error.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;
/// A stream of file or directory paths, relative to the disk's root. The disk reads the paths as
/// the stream is polled.
pub type EntryStream = Pin<Box<dyn Stream<Item = Result<String>> + Send + 'static>>;

/// A file's size, MIME type, and modification time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Metadata {
    /// The file's size in bytes.
    pub size: u64,
    /// The file's MIME type, or `None` when the disk doesn't know it.
    pub content_type: Option<String>,
    /// When the file was last modified, or `None` when the disk doesn't report it.
    pub last_modified: Option<SystemTime>,
}

/// An open file, which [`Disk::read_stream`] returns. Its metadata describes the same file that
/// the stream reads, even when another writer replaces the file while it is being read.
#[non_exhaustive]
pub struct ReadFile {
    /// The file's size, MIME type, and modification time.
    pub metadata: Metadata,
    /// The file's contents. A read that fails partway yields an error.
    pub stream: ByteStream,
}

impl fmt::Debug for ReadFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// A named place to keep files: a local directory, an S3 or Laravel Cloud bucket, or a read-through
/// pair of disks.
///
/// Get a disk with [`storage::disk`](super::disk) or
/// [`storage::default_disk`](super::default_disk). Clones are cheap and share the same disk. A
/// clone of a [fake](super::fake) disk keeps its temporary directory alive.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::storage;
///
/// let reports = storage::disk("s3")?;
/// reports.put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;
///
/// let contents = reports.get("reports/monthly.csv").await?;
/// # Ok(()) }
/// ```
///
/// Operations on a local disk panic outside an application context. To use a disk in a task,
/// spawn the task with [`laravel::task::spawn`](crate::task::spawn), not `tokio::spawn`.
#[derive(Clone, Debug)]
pub struct Disk(pub(crate) Arc<Backend>);

pub(crate) enum Backend {
    Store(Store),
    ReadThrough {
        primary: Disk,
        fallback: Disk,
        promotion: Promotion,
    },
}

/// A backend that holds files. Writes and promotions always go to a `Store`.
pub(crate) enum Store {
    Local(Arc<Local>),
    #[cfg(feature = "s3")]
    S3(super::s3::S3),
    LaravelCloud(super::laravel_cloud::LaravelCloud),
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(store) => store.fmt(f),
            Self::ReadThrough {
                primary,
                fallback,
                promotion,
            } => f
                .debug_struct("ReadThrough")
                .field("primary", primary)
                .field("fallback", fallback)
                .field("promotion", promotion)
                .finish(),
        }
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(local) => f
                .debug_struct("Local")
                .field("root", &local.root)
                .field("fake", &local.fake.as_ref().map(|fake| &fake.name))
                .finish_non_exhaustive(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => f.debug_struct("S3").field("config", &s3.config).finish_non_exhaustive(),
            Self::LaravelCloud(cloud) => f
                .debug_struct("LaravelCloud")
                .field("config", &cloud.config)
                .finish_non_exhaustive(),
        }
    }
}

impl Disk {
    /// Opens a file for streaming, with no limit on its size. On a read-through disk, a file read
    /// from the fallback is copied to the primary before `read_stream` returns, as the disk's
    /// promotion setting specifies.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read. With
    /// [`Promotion::Required`](crate::config::filesystems::Promotion::Required), also fails when
    /// the copy to the primary fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn read_stream(&self, path: &str) -> impl Future<Output = Result<ReadFile>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.read(&path).await
        })
    }

    fn read<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<ReadFile>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.read_range(path, None).await,
                Backend::ReadThrough {
                    primary,
                    fallback,
                    promotion,
                } => {
                    match primary.read(path).await {
                        Err(error) if error.is::<NotFound>() => {}
                        result => return result,
                    }
                    let read = fallback.read(path).await?;
                    if *promotion == Promotion::Disabled {
                        return Ok(read);
                    }

                    primary.promote(path, read, *promotion).await
                }
            }
        })
    }

    /// Copies a file that the fallback returned to this primary disk, and returns the file. The
    /// file is spooled to a temporary file first, so the caller reads it once the copy is done.
    async fn promote(&self, path: &str, mut read: ReadFile, promotion: Promotion) -> Result<ReadFile> {
        let file = crate::task::spawn_blocking(tempfile::tempfile).await??;
        let mut spool = tokio::fs::File::from_std(file);
        while let Some(chunk) = read.stream.next().await {
            spool.write_all(&chunk?).await?;
        }
        spool.flush().await?;
        spool.rewind().await?;

        // Another reader may have promoted the file while this one spooled it...
        match self.read(path).await {
            Err(error) if error.is::<NotFound>() => {}
            result => return result,
        }

        let upload = spool.try_clone().await?;
        if let Err(error) = self.write_boxed(path, super::local::stream_file(upload)).await {
            if promotion == Promotion::Required {
                return Err(error);
            }
            crate::error::report_from_framework(error);
        }

        spool.rewind().await?;
        Ok(ReadFile {
            metadata: read.metadata,
            stream: super::local::stream_file(spool),
        })
    }

    async fn write_boxed(&self, path: &str, stream: ByteStream) -> Result<()> {
        let path = normalize(path, false)?;
        self.write_store().write(&path, stream).await
    }

    /// Writes a stream to `path`, replacing any file there. A local disk replaces the file only after
    /// the whole stream is written. A read-through disk writes to its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, with the stream's
    /// error, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn write_stream<S, E>(&self, path: &str, stream: S) -> impl Future<Output = Result<()>> + Send
    where
        S: Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
        E: Into<crate::Error> + 'static,
    {
        crate::error::returned_here(async move { self.write_boxed(path, Box::pin(stream.map_err(Into::into))).await })
    }

    /// Writes `contents` to `path`, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put(&self, path: &str, contents: impl Contents) -> impl Future<Output = Result<()>> + Send {
        let contents = contents.into_bytes();

        crate::error::returned_here(async move {
            self.write_boxed(path, Box::pin(futures_util::stream::once(async { Ok(contents) })))
                .await
        })
    }

    /// Stores an upload in `directory` under a random 40-character name, and returns its path. The
    /// name ends with the [extension](crate::http::UploadedFile::extension) of the upload's
    /// content, when it has one. An empty `directory` stores the file at the disk's root.
    ///
    /// ```no_run
    /// # async fn example(avatar: laravel::http::UploadedFile) -> laravel::Result<()> {
    /// let path = laravel::storage::disk("public")?.put_file("avatars", &avatar).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory, when the upload
    /// can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put_file(
        &self,
        directory: &str,
        file: &crate::http::UploadedFile,
    ) -> impl Future<Output = Result<String>> + Send {
        crate::error::returned_here(async move {
            let mut name = crate::str::random(40);
            if let Some(extension) = file.extension() {
                name.push('.');
                name.push_str(extension);
            }
            self.put_file_as(directory, file, &name).await
        })
    }

    /// Stores an upload as `directory/name`, and returns its path.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory or name, when the
    /// upload can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn put_file_as(
        &self,
        directory: &str,
        file: &crate::http::UploadedFile,
        name: &str,
    ) -> impl Future<Output = Result<String>> + Send {
        crate::error::returned_here(async move {
            let directory = normalize(directory, true)?;
            let name = normalize(name, false)?;
            let path = if directory.is_empty() {
                name
            } else {
                format!("{directory}/{name}")
            };
            let source = tokio::fs::File::open(file.path()).await?;
            self.write_boxed(&path, super::local::stream_file(source)).await?;
            Ok(path)
        })
    }

    /// Reads a file of up to 8 MiB into memory. For larger files, use
    /// [`get_with_limit`](Self::get_with_limit) or [`read_stream`](Self::read_stream).
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`TooLarge`](super::TooLarge) when it's over 8 MiB, or when
    /// [`read_stream`](Self::read_stream) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn get(&self, path: &str) -> impl Future<Output = Result<Bytes>> + Send {
        self.get_with_limit(path, 8 * 1024 * 1024)
    }

    /// Reads a file of up to `limit` bytes into memory. The limit also applies to the bytes
    /// actually read, so a file that grows during the read can't exceed it.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`TooLarge`](super::TooLarge) when it's over `limit`, or when
    /// [`read_stream`](Self::read_stream) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn get_with_limit(&self, path: &str, limit: u64) -> impl Future<Output = Result<Bytes>> + Send {
        crate::error::returned_here(async move {
            let mut read = self.read_stream(path).await?;
            if read.metadata.size > limit {
                return Err(error::too_large(limit));
            }
            let mut bytes = BytesMut::new();
            while let Some(chunk) = read.stream.next().await {
                let chunk = chunk?;
                if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
                    return Err(error::too_large(limit));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes.freeze())
        })
    }

    /// Reads a JSON file of up to 8 MiB as a `T`.
    ///
    /// # Errors
    ///
    /// Fails when [`get`](Self::get) fails, or when the file isn't JSON that matches `T`.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> impl Future<Output = Result<T>> + Send {
        crate::error::returned_here(async move { Ok(serde_json::from_slice(&self.get(path).await?)?) })
    }

    /// Returns a file's size, MIME type, and modification time. A read-through disk reads them
    /// from the primary when the primary has the file, and otherwise from the fallback, without
    /// copying the file.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn metadata(&self, path: &str) -> impl Future<Output = Result<Metadata>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.metadata_inner(&path).await
        })
    }

    fn metadata_inner<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Metadata>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.metadata(path).await,
                Backend::ReadThrough { primary, fallback, .. } => match primary.metadata_inner(path).await {
                    Err(error) if error.is::<NotFound>() => fallback.metadata_inner(path).await,
                    result => result,
                },
            }
        })
    }

    /// Whether a file exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read. A disk that can't be read is an error, not a missing file.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move {
            match self.metadata(path).await {
                Ok(_) => Ok(true),
                Err(error) if error.is::<NotFound>() => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    /// Whether a file is missing. See [`exists`](Self::exists).
    ///
    /// # Errors
    ///
    /// Fails when [`exists`](Self::exists) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn missing(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move { Ok(!self.exists(path).await?) })
    }

    /// The filesystem path of `path` on a local disk, for a tool that needs a real file, such as
    /// an image library or a command-line program. An empty `path` is the disk's root. Returns
    /// `None` for a disk that isn't local, such as an S3 bucket. A read-through disk gives its
    /// primary's path, even for a file that so far exists only on its fallback. The file and its
    /// parent directories don't have to exist yet.
    ///
    /// ```no_run
    /// # fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// if let Some(path) = storage::disk("local")?.path("imports/orders.csv")? {
    ///     // Hand `path` to a program that reads files...
    /// #   let _ = path;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path.
    #[track_caller]
    pub fn path(&self, path: &str) -> Result<Option<PathBuf>> {
        let path = normalize(path, true)?;

        Ok(match self.write_store() {
            Store::Local(local) => Some(if path.is_empty() {
                local.root.clone()
            } else {
                local.root.join(path)
            }),
            #[cfg(feature = "s3")]
            Store::S3(_) => None,
            Store::LaravelCloud(_) => None,
        })
    }

    /// The S3 client, bucket, and object keys of an S3 disk, for requests that `Disk` has no method
    /// for. The client uses the disk's credentials, endpoint, and timeouts. A read-through disk
    /// gives its primary's bucket. Needs the `s3` feature.
    ///
    /// The client sends each request as you build it, without the disk's encryption and storage
    /// class. This example tags a file:
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage::{self, aws_sdk_s3::types::{Tag, Tagging}};
    ///
    /// let uploads = storage::disk("uploads")?.s3_bucket().await?;
    /// let status = Tag::builder().key("status").value("reviewed").build()?;
    ///
    /// uploads
    ///     .client
    ///     .put_object_tagging()
    ///     .bucket(&uploads.bucket)
    ///     .key(uploads.key("photos/hero.jpg")?)
    ///     .tagging(Tagging::builder().tag_set(status).build()?)
    ///     .send()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the disk isn't an S3 disk, which includes a [fake](super::fake) S3 disk.
    #[cfg(feature = "s3")]
    #[track_caller]
    pub fn s3_bucket(&self) -> impl Future<Output = Result<super::S3Bucket>> + Send {
        crate::error::returned_here(async move {
            match self.write_store() {
                Store::S3(s3) => Ok(s3.bucket().await),
                Store::Local(_) | Store::LaravelCloud(_) => {
                    Err(error::unsupported("only an S3 disk that isn't faked has an S3 bucket"))
                }
            }
        })
    }

    /// Returns a file's size in bytes, from [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn size(&self, path: &str) -> impl Future<Output = Result<u64>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.size) })
    }

    /// Returns a file's modification time, or `None` when the disk doesn't report it, from
    /// [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn last_modified(&self, path: &str) -> impl Future<Output = Result<Option<SystemTime>>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.last_modified) })
    }

    /// Returns a file's MIME type, or `None` when the disk doesn't know it, from
    /// [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails when [`metadata`](Self::metadata) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn mime_type(&self, path: &str) -> impl Future<Output = Result<Option<String>>> + Send {
        crate::error::returned_here(async move { Ok(self.metadata(path).await?.content_type) })
    }

    /// Deletes a file. Deleting a missing file succeeds. A read-through disk deletes the file from
    /// its fallback, then from its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.delete_inner(&path).await
        })
    }

    fn delete_inner<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.delete(path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.exists(path).await? {
                        fallback.delete_inner(path).await?;
                    }
                    primary.delete_inner(path).await
                }
            }
        })
    }

    /// Deletes several files. S3 and Laravel Cloud disks delete up to 1,000 files with each request.
    /// Deleting a missing file succeeds. A read-through disk deletes the files from its fallback,
    /// then from its primary.
    ///
    /// When some files can't be deleted, the others still are, and the error lists the files that
    /// are left:
    ///
    /// ```no_run
    /// use laravel::storage::{self, DeleteFailed};
    ///
    /// # async fn example(reports: Vec<String>) -> laravel::Result<()> {
    /// if let Err(error) = storage::disk("s3")?.delete_many(&reports).await {
    ///     let Some(failed) = error.downcast_ref::<DeleteFailed>() else {
    ///         return Err(error);
    ///     };
    ///     for (path, reason) in failed.failures() {
    ///         tracing::warn!("{path} is still on the disk: {reason:#}");
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, before deleting any
    /// file, or with [`DeleteFailed`](super::DeleteFailed) when some files can't be deleted.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn delete_many(&self, paths: impl IntoIterator<Item: AsRef<str>>) -> impl Future<Output = Result<()>> + Send {
        let paths = paths
            .into_iter()
            .map(|path| normalize(path.as_ref(), false))
            .collect::<Result<Vec<_>>>();

        crate::error::returned_here(async move {
            let failures = self.delete_many_inner(&paths?).await;
            if failures.is_empty() {
                return Ok(());
            }

            Err(error::delete_failed(failures))
        })
    }

    fn delete_many_inner<'a>(&'a self, paths: &'a [String]) -> BoxFuture<'a, Vec<(String, Error)>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.delete_many(paths).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    let mut failures = Vec::new();
                    for (path, error) in fallback.delete_many_inner(paths).await {
                        // A read-only fallback also refuses paths that it has no file for...
                        if !matches!(fallback.exists(&path).await, Ok(false)) {
                            failures.push((path, error));
                        }
                    }

                    let kept: HashSet<&str> = failures.iter().map(|(path, _)| path.as_str()).collect();
                    let paths: Vec<String> = paths
                        .iter()
                        .filter(|path| !kept.contains(path.as_str()))
                        .cloned()
                        .collect();
                    failures.extend(primary.delete_many_inner(&paths).await);

                    failures
                }
            }
        })
    }

    /// Copies a file to `destination` on this disk, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path or a copy onto itself, or when the
    /// disk can't be read or written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy(&self, path: &str, destination: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let Backend::ReadThrough { primary, fallback, .. } = &*self.0 else {
                return self.copy_to_disk_as(self, path, destination).await;
            };

            if primary.exists(path).await? {
                Box::pin(primary.copy(path, destination)).await
            } else {
                fallback.copy_to_disk_as(primary, path, destination).await
            }
        })
    }

    /// Moves a file to `destination` on this disk, replacing any file there. A local disk renames
    /// the file. Other disks copy the file and then delete the original.
    ///
    /// # Errors
    ///
    /// Fails when [`copy`](Self::copy) fails, or when the original can't be deleted. A failed
    /// deletion leaves both files in place.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to(&self, path: &str, destination: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let Backend::ReadThrough { primary, fallback, .. } = &*self.0 else {
                return self.move_to_disk_as(self, path, destination).await;
            };

            let path = normalize(path, false)?;
            let destination = normalize(destination, false)?;
            if self
                .deletes_destination(&path, primary.write_store(), &destination)
                .await?
            {
                return Err(error::invalid_path(&destination, "can't move a file onto itself"));
            }

            if primary.exists(&path).await? {
                Box::pin(primary.move_to(&path, &destination)).await?;
            } else {
                fallback.copy_to_disk_as(primary, &path, &destination).await?;
            }
            if fallback.exists(&path).await? {
                fallback.delete(&path).await?;
            }

            Ok(())
        })
    }

    /// Copies a file to the same path on another disk, such as another S3 bucket. Use
    /// [`copy_to_disk_as`](Self::copy_to_disk_as) to store the file at a different path.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// let local = storage::disk("local")?;
    /// local.copy_to_disk(&storage::disk("s3")?, "reports/monthly.csv").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when [`copy_to_disk_as`](Self::copy_to_disk_as) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy_to_disk(&self, destination: &Disk, path: &str) -> impl Future<Output = Result<()>> + Send {
        self.copy_to_disk_as(destination, path, path)
    }

    /// Copies a file to `destination_path` on another disk. Between S3 disks, S3 copies the object
    /// itself when it can. Other transfers stream the bytes from one disk to the other.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or for a transfer onto
    /// the file itself, which includes S3 disks with the same bucket name and key, even on other
    /// endpoints. Also fails when the file can't be read or written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn copy_to_disk_as(
        &self,
        destination: &Disk,
        path: &str,
        destination_path: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(self.transfer(destination, path, destination_path, false))
    }

    /// Moves a file to the same path on another disk, then deletes the original. Use
    /// [`move_to_disk_as`](Self::move_to_disk_as) to store the file at a different path. Another
    /// process may see the file on both disks before the original is deleted.
    ///
    /// # Errors
    ///
    /// Fails when [`move_to_disk_as`](Self::move_to_disk_as) fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to_disk(&self, destination: &Disk, path: &str) -> impl Future<Output = Result<()>> + Send {
        self.move_to_disk_as(destination, path, path)
    }

    /// Moves a file to `destination_path` on another disk, then deletes the original. A move
    /// within one local root renames the file. Between S3 disks, S3 copies the object itself when
    /// it can. Other transfers stream the bytes. Another process may see the file on both disks
    /// before the original is deleted.
    ///
    /// # Errors
    ///
    /// Fails when [`copy_to_disk_as`](Self::copy_to_disk_as) fails, or when the original can't be
    /// deleted.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn move_to_disk_as(
        &self,
        destination: &Disk,
        path: &str,
        destination_path: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(self.transfer(destination, path, destination_path, true))
    }

    async fn transfer(&self, destination: &Disk, path: &str, destination_path: &str, delete: bool) -> Result<()> {
        let path = normalize(path, false)?;
        let destination_path = normalize(destination_path, false)?;
        let source_store = self.read_store(&path).await?;
        let destination_store = destination.write_store();
        if source_store
            .same_object(&path, destination_store, &destination_path)
            .await?
            || (delete
                && self
                    .deletes_destination(&path, destination_store, &destination_path)
                    .await?)
        {
            return Err(error::invalid_path(
                &destination_path,
                "can't transfer a file onto itself",
            ));
        }

        if delete
            && let (Backend::Store(Store::Local(source)), Store::Local(target)) = (&*self.0, destination_store)
            && source.same_root(target).await?
            && source.rename(&path, &destination_path).await?
        {
            return Ok(());
        }

        let copied = match &*self.0 {
            Backend::Store(source) => destination_store.copy_from(source, &path, &destination_path).await?,
            Backend::ReadThrough { .. } => false,
        };
        if !copied {
            let read = self.read_stream(&path).await?;
            destination.write_boxed(&destination_path, read.stream).await?;
        }

        if delete {
            self.delete(&path).await?;
        }

        Ok(())
    }

    /// Lists the files directly in the directory at `path`, relative to the disk's root. An empty
    /// `path` lists the root. A read-through disk lists its primary. For an invalid path, the
    /// stream yields an error.
    #[track_caller]
    pub fn files(&self, path: &str) -> EntryStream {
        self.list(path, false, false)
    }

    /// Lists the files in the directory at `path` and its subdirectories, relative to the disk's
    /// root. An empty `path` lists the root. A read-through disk lists its primary. For an invalid
    /// path, the stream yields an error.
    #[track_caller]
    pub fn all_files(&self, path: &str) -> EntryStream {
        self.list(path, true, false)
    }

    /// Lists the directories directly in the directory at `path`, relative to the disk's root. An
    /// empty `path` lists the root. A read-through disk lists its primary. For an invalid path,
    /// the stream yields an error.
    #[track_caller]
    pub fn directories(&self, path: &str) -> EntryStream {
        self.list(path, false, true)
    }

    /// Lists the directories in the directory at `path` and its subdirectories, relative to the
    /// disk's root. An empty `path` lists the root. A read-through disk lists its primary. For an
    /// invalid path, the stream yields an error.
    #[track_caller]
    pub fn all_directories(&self, path: &str) -> EntryStream {
        self.list(path, true, true)
    }

    #[track_caller]
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        let path = match normalize(path, true) {
            Ok(path) => path,
            Err(e) => return Box::pin(futures_util::stream::once(async { Err(e) })),
        };
        self.write_store().list(path, recursive, directories)
    }

    /// Creates a directory and any missing parent directories. Succeeds when the directory
    /// already exists. A read-through disk creates the directory on its primary. S3 has no
    /// directories, only shared path prefixes, so an S3 disk writes an empty object named after
    /// the directory with a trailing `/`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn make_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            self.write_store().make_directory(&path).await
        })
    }

    /// Whether a directory exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn directory_exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            match &*self.0 {
                Backend::Store(store) => store.directory_exists(&path).await,
                Backend::ReadThrough { primary, fallback, .. } => Ok(Box::pin(primary.directory_exists(&path)).await?
                    || Box::pin(fallback.directory_exists(&path)).await?),
            }
        })
    }

    /// Deletes a directory and everything in it. S3 and Laravel Cloud disks delete up to 1,000 files
    /// with each request. A read-through disk deletes the directory from its fallback, then from its
    /// primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, including the disk's
    /// root, or when the disk can't be written. When a bucket can't delete some of the files, fails
    /// with [`DeleteFailed`](super::DeleteFailed) after the first request that left files behind.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn delete_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            match &*self.0 {
                Backend::Store(store) => store.delete_directory(&path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.directory_exists(&path).await? {
                        Box::pin(fallback.delete_directory(&path)).await?;
                    }
                    Box::pin(primary.delete_directory(&path)).await
                }
            }
        })
    }

    pub(crate) fn write_store(&self) -> &Store {
        match &*self.0 {
            Backend::Store(store) => store,
            Backend::ReadThrough { primary, .. } => primary.write_store(),
        }
    }

    /// The store that holds a file now: a read-through disk's primary when the primary has the
    /// file, or else its fallback.
    pub(crate) async fn read_store(&self, path: &str) -> Result<&Store> {
        let mut disk = self;
        loop {
            disk = match &*disk.0 {
                Backend::Store(store) => return Ok(store),
                Backend::ReadThrough { primary, .. } if primary.exists(path).await? => primary,
                Backend::ReadThrough { fallback, .. } => fallback,
            };
        }
    }

    fn deletes_destination<'a>(
        &'a self,
        path: &'a str,
        other: &'a Store,
        destination: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::ReadThrough { primary, fallback, .. } => {
                    Ok(primary.deletes_destination(path, other, destination).await?
                        || fallback.deletes_destination(path, other, destination).await?)
                }
                Backend::Store(store) => {
                    if store.same_location(path, other, destination).await? {
                        return Ok(true);
                    }
                    if !self.exists(path).await? {
                        return Ok(false);
                    }
                    store.same_object(path, other, destination).await
                }
            }
        })
    }
}

/// Calls the same method on whichever driver the store holds.
macro_rules! on_driver {
    ($store:expr, $driver:ident => $call:expr) => {
        match $store {
            Store::Local($driver) => $call,
            #[cfg(feature = "s3")]
            Store::S3($driver) => $call,
            Store::LaravelCloud($driver) => $call,
        }
    };
}

impl Store {
    pub(crate) async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        on_driver!(self, driver => driver.read_range(path, range).await)
            .map_err(|error| self.failed("read", path, error))
    }

    async fn write(&self, path: &str, stream: ByteStream) -> Result<()> {
        on_driver!(self, driver => driver.write(path, stream).await).map_err(|error| self.failed("write", path, error))
    }

    async fn metadata(&self, path: &str) -> Result<Metadata> {
        on_driver!(self, driver => driver.metadata(path).await).map_err(|error| self.failed("read", path, error))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.delete(path).await).map_err(|error| self.failed("delete", path, error))
    }

    async fn delete_many(&self, paths: &[String]) -> Vec<(String, Error)> {
        on_driver!(self, driver => driver.delete_many(paths).await)
            .into_iter()
            .map(|(path, error)| {
                let error = self.failed("delete", &path, error);
                (path, error)
            })
            .collect()
    }

    async fn make_directory(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.make_directory(path).await)
            .map_err(|error| self.failed("create", path, error))
    }

    async fn directory_exists(&self, path: &str) -> Result<bool> {
        on_driver!(self, driver => driver.directory_exists(path).await)
    }

    async fn delete_directory(&self, path: &str) -> Result<()> {
        on_driver!(self, driver => driver.delete_directory(path).await)
            .map_err(|error| self.failed("delete", path, error))
    }

    fn list(&self, path: String, recursive: bool, directories: bool) -> EntryStream {
        on_driver!(self, driver => driver.clone().list(path, recursive, directories))
    }

    /// Adds the operation and the file's location to `error`, unless it's a
    /// [`NotFound`](super::NotFound), which already names its path.
    fn failed(&self, operation: &str, path: &str, error: crate::Error) -> crate::Error {
        if error.is::<NotFound>() {
            return error;
        }
        let location = match self {
            Self::Local(local) => local.root.join(path).display().to_string(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => format!("s3://{}/{}", s3.config.bucket, s3.key(path)),
            Self::LaravelCloud(cloud) => format!("laravel-cloud://{}/{path}", cloud.config.bucket),
        };

        error.context(format!("can't {operation} `{location}`"))
    }

    /// Copies an object between buckets on the bucket's side. Returns `false` when the stores
    /// can't, so the caller streams the bytes instead.
    async fn copy_from(&self, source: &Store, path: &str, destination: &str) -> Result<bool> {
        match (source, self) {
            #[cfg(feature = "s3")]
            (Self::S3(source), Self::S3(target)) => target.copy_from(source, path, destination).await,
            (Self::LaravelCloud(source), Self::LaravelCloud(target)) => {
                target.copy_from(source, path, destination).await
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn local_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) => local.mount.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn fake_without_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) if local.mount.is_none() => local.fake.as_ref().map(|fake| fake.name.as_str()),
            _ => None,
        }
    }

    pub(crate) fn public_url(&self) -> Result<Option<String>> {
        match self {
            Self::Local(local) => Ok(if local.public { local.mount.clone() } else { None }),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3.public_url().map(Some),
            Self::LaravelCloud(cloud) => Ok(cloud.public_url()),
        }
    }

    async fn same_location(&self, path: &str, other: &Store, destination: &str) -> Result<bool> {
        match (self, other) {
            #[cfg(feature = "s3")]
            // Different endpoints and signing regions may still address the same bucket...
            (Self::S3(a), Self::S3(b)) => Ok(a.config.bucket == b.config.bucket && a.key(path) == b.key(destination)),
            _ if path != destination => Ok(false),
            (Self::Local(a), Self::Local(b)) => a.same_root(b).await,
            (Self::LaravelCloud(a), Self::LaravelCloud(b)) => {
                Ok(a.config.bucket == b.config.bucket && a.config.endpoint == b.config.endpoint)
            }
            _ => Ok(false),
        }
    }

    async fn same_object(&self, path: &str, other: &Store, destination: &str) -> Result<bool> {
        if self.same_location(path, other, destination).await? {
            return Ok(true);
        }
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a.same_file(path, b, destination).await,
            _ => Ok(false),
        }
    }
}

/// The name prefix of a local write's temporary file, which paths can't use.
pub(super) const TEMPORARY_PREFIX: &str = ".laravel-storage-";

#[track_caller]
pub(crate) fn normalize(path: &str, allow_empty: bool) -> Result<String> {
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(error::invalid_path(
            path,
            "storage paths must be relative and contain no control characters or backslashes",
        ));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.starts_with(TEMPORARY_PREFIX) {
            return Err(error::invalid_path(
                path,
                format!("the `{TEMPORARY_PREFIX}` prefix is reserved for unpublished writes"),
            ));
        }
        match part {
            "" | "." => {}
            ".." => return Err(error::invalid_path(path, "parent traversal is forbidden")),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() && !allow_empty {
        return Err(error::invalid_path(path, "an object path is required"));
    }
    Ok(parts.join("/"))
}

/// What [`Disk::put`] writes. Owned bytes or text are taken without copying, and a borrowed
/// `&str`, `&String`, `&[u8]`, or `&Vec<u8>` is copied.
pub trait Contents {
    /// Converts the contents into the bytes to write.
    fn into_bytes(self) -> Bytes;
}

macro_rules! owned_contents {
    ($($type:ty),*) => {$(
        impl Contents for $type {
            fn into_bytes(self) -> Bytes {
                Bytes::from(self)
            }
        }
    )*};
}

owned_contents!(Bytes, Vec<u8>, String, Box<[u8]>);

macro_rules! borrowed_contents {
    ($($type:ty),*) => {$(
        impl Contents for &$type {
            fn into_bytes(self) -> Bytes {
                Bytes::copy_from_slice(AsRef::<[u8]>::as_ref(self))
            }
        }
    )*};
}

borrowed_contents!(str, String, [u8], Vec<u8>);

impl Contents for &Bytes {
    fn into_bytes(self) -> Bytes {
        self.clone()
    }
}

impl<const N: usize> Contents for &[u8; N] {
    fn into_bytes(self) -> Bytes {
        Bytes::copy_from_slice(self)
    }
}
