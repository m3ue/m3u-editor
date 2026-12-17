use super::Disk;
use crate::Result;
use std::ops::Deref;

/// A fake disk for tests, which [`storage::fake`](super::fake) returns. It is a [`Disk`] in a
/// temporary directory, with assertions about its files.
///
/// Every clone, and every handle that the application resolves, keeps the directory alive.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let disk = laravel::storage::fake("public")?;
///
/// // Upload an avatar through the application...
///
/// disk.assert_exists("avatars/1.png").await;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct FakeDisk(pub(super) Disk);

impl Deref for FakeDisk {
    type Target = Disk;

    fn deref(&self) -> &Disk {
        &self.0
    }
}

impl FakeDisk {
    /// Asserts that a file exists.
    ///
    /// # Panics
    ///
    /// Panics when the file is absent or the existence check fails.
    pub async fn assert_exists(&self, path: &str) {
        assert!(
            self.exists(path)
                .await
                .unwrap_or_else(|error| panic!("storage existence check for `{path}` failed: {error}")),
            "expected storage file `{path}` to exist"
        );
    }

    /// Asserts that a file is missing.
    ///
    /// # Panics
    ///
    /// Panics when the file exists or the existence check fails.
    pub async fn assert_missing(&self, path: &str) {
        assert!(
            self.missing(path)
                .await
                .unwrap_or_else(|error| panic!("storage existence check for `{path}` failed: {error}")),
            "expected storage file `{path}` to be missing"
        );
    }

    /// Asserts that a file's contents are exactly `expected`. Reads up to 8 MiB.
    ///
    /// # Panics
    ///
    /// Panics when the file can't be read or its contents differ.
    pub async fn assert_contents(&self, path: &str, expected: impl AsRef<[u8]>) {
        assert_eq!(
            self.get(path)
                .await
                .unwrap_or_else(|error| panic!("storage read of `{path}` failed: {error}"))
                .as_ref(),
            expected.as_ref(),
            "unexpected storage file contents for `{path}`"
        );
    }
}

/// Replaces a disk with a [`FakeDisk`] for this application. Call it before the application
/// resolves any disk. [`StorageManager::fake`](super::StorageManager::fake) describes the fake.
///
/// # Errors
///
/// Fails when any disk has been resolved, when no disk has the name, or when the temporary
/// directory can't be created.
///
/// # Panics
///
/// Panics outside an application context.
pub fn fake(name: &str) -> Result<FakeDisk> {
    super::manager().fake(name)
}
