use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, OpenOptions};
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;

use super::disk::TEMPORARY_PREFIX;
use super::{ByteStream, EntryStream, Metadata, ReadFile, error};
use crate::config::filesystems::LocalDisk;
use crate::context::Internals;
use crate::{Error, Result};

pub(crate) struct Local {
    pub root: PathBuf,
    dir: tokio::sync::OnceCell<Arc<Dir>>,
    /// The directories that symlinked directories in the disk point to, by their real path.
    linked: Arc<Mutex<HashMap<PathBuf, Arc<Dir>>>>,
    pub mount: Option<String>,
    pub public: bool,
    pub fake: Option<Fake>,
}

/// A fake disk's name and the temporary directory that every handle and pending write keeps alive.
#[derive(Debug)]
pub(crate) struct Fake {
    pub name: String,
    directory: Arc<tempfile::TempDir>,
}

impl Fake {
    pub fn new(name: &str) -> Result<Self> {
        Ok(Self {
            name: name.into(),
            directory: Arc::new(tempfile::tempdir()?),
        })
    }
}

impl Local {
    pub fn new(root: PathBuf, config: &LocalDisk) -> Self {
        Self {
            root,
            dir: tokio::sync::OnceCell::new(),
            linked: Arc::default(),
            mount: config.mount.clone(),
            public: config.public,
            fake: None,
        }
    }

    pub fn fake(fake: Fake, config: Option<&LocalDisk>) -> Self {
        Self {
            root: fake.directory.path().into(),
            dir: tokio::sync::OnceCell::new(),
            linked: Arc::default(),
            mount: config.and_then(|config| config.mount.clone()),
            public: config.is_some_and(|config| config.public),
            fake: Some(fake),
        }
    }

    fn lifetime(&self) -> Option<Arc<tempfile::TempDir>> {
        self.fake.as_ref().map(|fake| fake.directory.clone())
    }

    async fn dir(&self) -> Result<Arc<Dir>> {
        self.dir
            .get_or_try_init(|| async {
                let root = self.root.clone();
                let lifetime = self.lifetime();
                crate::task::spawn_blocking(move || {
                    let _lifetime = lifetime;
                    std::fs::create_dir_all(&root)?;
                    Dir::open_ambient_dir(root, ambient_authority()).map(Arc::new)
                })
                .await?
                .map_err(Into::into)
            })
            .await
            .cloned()
    }

    /// The directory a path is in and the path within it, following symlinked directories as
    /// Laravel's local disk does, also when they point outside the disk's root (a folder linked
    /// to another volume). Every other path stays in its directory's sandbox: `..`, absolute
    /// paths and symlinked files still can't leave it.
    async fn locate(&self, path: &str) -> Result<(Arc<Dir>, String)> {
        let root = self.dir().await?;
        let parts: Vec<String> = match Path::new(path)
            .components()
            .map(|component| match component {
                Component::Normal(part) => part.to_str().map(|part| Some(part.to_owned())),
                Component::CurDir => Some(None),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
        {
            Some(parts) => parts.into_iter().flatten().collect(),
            None => return Ok((root, path.to_owned())),
        };
        let base = self.root.clone();
        let linked = Arc::clone(&self.linked);
        let unchanged = path.to_owned();
        crate::task::spawn_blocking(move || -> Result<(Arc<Dir>, String)> {
            let (mut dir, mut base, mut start) = (root, base, 0);
            for end in 0..parts.len() {
                let within = parts[start..=end].join("/");
                match dir.symlink_metadata(&within) {
                    Ok(metadata) if metadata.is_symlink() => {}
                    Ok(_) => continue,
                    Err(_) => break,
                }
                let Ok(target) = std::fs::canonicalize(base.join(&within)) else {
                    break;
                };
                if !target.is_dir() {
                    break;
                }
                let opened = linked.lock().expect("linked directories").get(&target).cloned();
                dir = match opened {
                    Some(dir) => dir,
                    None => {
                        let opened = Arc::new(Dir::open_ambient_dir(&target, ambient_authority())?);
                        linked
                            .lock()
                            .expect("linked directories")
                            .insert(target.clone(), Arc::clone(&opened));
                        opened
                    }
                };
                base = target;
                start = end + 1;
            }
            if start == 0 {
                return Ok((dir, unchanged));
            }
            let rest = parts[start..].join("/");
            Ok((dir, if rest.is_empty() { ".".to_owned() } else { rest }))
        })
        .await?
    }

    /// Like [`Self::locate`], but a symlink at the path itself is the entry, not its target, so
    /// deleting a linked directory removes the link (as `std::fs::remove_dir_all` does) rather
    /// than what it points to.
    async fn locate_entry(&self, path: &str) -> Result<(Arc<Dir>, String)> {
        let trimmed = path.trim_end_matches('/');
        match trimmed.rsplit_once('/') {
            Some((parent, name)) if !parent.is_empty() && !matches!(name, "" | "." | "..") => {
                let (dir, parent) = self.locate(parent).await?;
                let path = if parent == "." { name.to_owned() } else { format!("{parent}/{name}") };
                Ok((dir, path))
            }
            _ => Ok((self.dir().await?, path.to_owned())),
        }
    }

    pub async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        let (dir, path) = self.locate(path).await?;
        let range = range.map(str::to_owned);
        crate::task::spawn_blocking(move || {
            let mut file = dir.open(&path).map_err(|e| error::io(&path, e))?;
            let metadata = file_metadata(&path, &file.metadata()?)?;
            if let Ok(Some((start, _))) = super::web::byte_range(range.as_deref(), metadata.size) {
                io::Seek::seek(&mut file, io::SeekFrom::Start(start))?;
            }
            Ok(ReadFile {
                metadata,
                stream: stream_file(file.into_std()),
            })
        })
        .await?
    }

    pub async fn write(&self, path: &str, mut stream: ByteStream) -> Result<()> {
        let (dir, path) = self.locate(path).await?;
        let path = PathBuf::from(path);
        let lifetime = self.lifetime();
        let mut temporary = crate::task::spawn_blocking(move || -> Result<_> {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            dir.create_dir_all(parent)?;
            let dir = Arc::new(dir.open_dir(parent)?);
            let destination = path
                .file_name()
                .ok_or_else(|| error::invalid_path(&path.to_string_lossy(), "the path has no file name"))?
                .to_owned();
            let temporary = format!("{TEMPORARY_PREFIX}{}", ulid::Ulid::generate());
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = dir.open_with(&temporary, &options)?;
            Ok(Temporary {
                dir,
                path: Some(temporary),
                destination,
                file: Some(file),
                context: crate::context::Context::expect("local storage write"),
                lifetime,
            })
        })
        .await??;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            temporary = crate::task::spawn_blocking(move || -> Result<_> {
                temporary.file().write_all(&chunk)?;
                Ok(temporary)
            })
            .await??;
        }

        // Once started, commit may outlive its caller, so it owns both the file and its cleanup guard...
        #[cfg(unix)]
        let public = self.public;
        crate::task::spawn_blocking(move || -> Result<()> {
            // Staging stays owner-only until complete, then public files become readable by web servers...
            #[cfg(unix)]
            if public {
                use std::os::unix::fs::PermissionsExt;
                let permissions = cap_std::fs::Permissions::from_std(std::fs::Permissions::from_mode(0o644));
                temporary.file().set_permissions(permissions)?;
            }
            temporary.file().sync_all()?;
            drop(temporary.file.take());
            let path = temporary.path.as_deref().expect("unpublished temporary file");
            temporary.dir.rename(path, &temporary.dir, &temporary.destination)?;
            temporary.path.take();
            Ok(())
        })
        .await?
    }

    /// Renames a regular file within this root. Returns `false` when only a copy can move the
    /// file.
    pub async fn rename(&self, path: &str, destination: &str) -> Result<bool> {
        let (dir, path) = self.locate(path).await?;
        let (to, destination) = self.locate(destination).await?;
        let destination = PathBuf::from(destination);
        crate::task::spawn_blocking(move || -> Result<bool> {
            if !dir.symlink_metadata(&path).map_err(|e| error::io(&path, e))?.is_file() {
                return Ok(false);
            }
            if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
                to.create_dir_all(parent)?;
            }
            match dir.rename(&path, &to, &destination) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
        .await?
    }

    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        let (dir, path) = self.locate(path).await?;
        crate::task::spawn_blocking(move || {
            let metadata = dir.metadata(&path).map_err(|e| error::io(&path, e))?;
            file_metadata(&path, &metadata)
        })
        .await?
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        let (dir, path) = self.locate_entry(path).await?;
        crate::task::spawn_blocking(move || ignore_missing(dir.remove_file(path))).await?
    }

    pub async fn delete_many(&self, paths: &[String]) -> Vec<(String, Error)> {
        let mut failures = Vec::new();
        for path in paths {
            if let Err(error) = self.delete(path).await {
                failures.push((path.clone(), error));
            }
        }

        failures
    }

    pub async fn make_directory(&self, path: &str) -> Result<()> {
        let (dir, path) = self.locate(path).await?;
        crate::task::spawn_blocking(move || dir.create_dir_all(path)).await??;
        Ok(())
    }

    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        let (dir, path) = self.locate(path).await?;
        crate::task::spawn_blocking(move || match dir.metadata(path) {
            Ok(metadata) => Ok(metadata.is_dir()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        })
        .await?
    }

    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        let (dir, path) = self.locate_entry(path).await?;
        crate::task::spawn_blocking(move || ignore_missing(dir.remove_dir_all(path))).await?
    }

    pub fn list(self: Arc<Self>, path: String, recursive: bool, directories: bool) -> EntryStream {
        Box::pin(async_stream::try_stream! {
            let (dir, located) = if path.is_empty() {
                (self.dir().await?, String::new())
            } else {
                let (dir, located) = self.locate(&path).await?;
                (dir, if located == "." { String::new() } else { located })
            };
            let root = Arc::clone(&dir);
            // Each directory's path on the disk and within the located directory...
            let mut stack = crate::task::spawn_blocking(move || -> Result<_> {
                let entries = match root.read_dir(if located.is_empty() { "." } else { &located }) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                    Err(e) => Err(e)?,
                };
                Ok(vec![(path, located, entries)])
            }).await??;
            loop {
                let root = Arc::clone(&dir);
                let (next_stack, entry) = crate::task::spawn_blocking(move || -> Result<_> {
                    while let Some((prefix, within, entries)) = stack.last_mut() {
                        let Some(entry) = entries.next() else { stack.pop(); continue; };
                        let entry = entry?;
                        let kind = entry.file_type()?;
                        if kind.is_symlink() { continue; }
                        let name = entry.file_name().into_string()
                            .map_err(|name| error::invalid_path(&name.to_string_lossy(), "the file name isn't UTF-8"))?;
                        if name.starts_with(TEMPORARY_PREFIX) { continue; }
                        let inner = if within.is_empty() { name.clone() } else { format!("{within}/{name}") };
                        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
                        if kind.is_dir() {
                            if recursive {
                                let entries = root.read_dir(&inner)?;
                                stack.push((path.clone(), inner, entries));
                            }
                            if directories { return Ok((stack, Some(path))); }
                        } else if kind.is_file() && !directories {
                            return Ok((stack, Some(path)));
                        }
                    }
                    Ok((stack, None))
                }).await??;
                stack = next_stack;
                let Some(entry) = entry else { break; };
                yield entry;
            }
        })
    }

    pub async fn same_root(&self, other: &Self) -> Result<bool> {
        if self.root == other.root {
            return Ok(true);
        }
        let a = self.root.clone();
        let b = other.root.clone();
        crate::task::spawn_blocking(move || match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        })
        .await
        .map_err(Into::into)
    }

    pub async fn same_file(&self, path: &str, other: &Self, destination: &str) -> Result<bool> {
        #[cfg(not(unix))]
        let same_path = self.same_root(other).await? && path == destination;
        let (a, path) = self.locate(path).await?;
        let (b, destination) = other.locate(destination).await?;
        crate::task::spawn_blocking(move || {
            let a = a.open(&path).map_err(|e| error::io(&path, e))?.into_std().metadata()?;
            let b = match b.open(destination) {
                Ok(file) => file.into_std().metadata()?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(e.into()),
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Ok(a.dev() == b.dev() && a.ino() == b.ino())
            }
            #[cfg(not(unix))]
            {
                let _ = (a, b);
                Ok(same_path)
            }
        })
        .await?
    }
}

struct Temporary {
    dir: Arc<Dir>,
    path: Option<String>,
    destination: std::ffi::OsString,
    file: Option<File>,
    context: crate::context::Context,
    lifetime: Option<Arc<tempfile::TempDir>>,
}

impl Temporary {
    fn file(&mut self) -> &mut File {
        self.file.as_mut().expect("the file stays open until the write commits")
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        let dir = self.dir.clone();
        let file = self.file.take();
        let lifetime = self.lifetime.take();
        let cleanup = move || {
            drop(file);
            let _ = dir.remove_file(path);
            drop(lifetime);
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            // An abandoned blocking result can be dropped after its task's context scope has exited...
            self.context.clone().sync_scope(|| {
                crate::task::spawn_blocking(cleanup);
            });
        } else {
            cleanup();
        }
    }
}

fn file_metadata(path: &str, metadata: &cap_std::fs::Metadata) -> Result<Metadata> {
    if !metadata.is_file() {
        return Err(error::not_found(path));
    }

    Ok(Metadata {
        size: metadata.len(),
        content_type: mime_guess::from_path(path).first_raw().map(str::to_owned),
        last_modified: metadata.modified().ok().map(|time| time.into_std()),
    })
}

/// Treats a file or directory that's already gone as removed.
fn ignore_missing(result: io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

pub(crate) fn stream_file(file: impl Into<tokio::fs::File>) -> ByteStream {
    let mut file = file.into();
    Box::pin(async_stream::try_stream! {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = file.read(&mut buffer).await?;
            if count == 0 { break; }
            yield Bytes::copy_from_slice(&buffer[..count]);
        }
    })
}
