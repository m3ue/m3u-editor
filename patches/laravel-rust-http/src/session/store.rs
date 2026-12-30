use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;

use crate::error::Result;
use crate::http::Request;

/// Keeps session payloads by session ID. Implement it to add a session driver of your own.
///
/// The built-in drivers are `cookie`, `file`, [`memory`](MemoryStore), `database`, and `redis`. A
/// package adds another driver, such as Memcached, by implementing this trait and registering a
/// named factory with [`Drivers::extend`](super::Drivers::extend):
///
/// ```
/// use std::time::Duration;
///
/// use laravel::session::{Identity, SessionStore, Write};
///
/// struct MemcachedStore { /* a client */ }
///
/// impl SessionStore for MemcachedStore {
///     async fn read(&self, id: &str, lifetime: Duration) -> laravel::Result<Option<String>> {
///         // get session:{id}...
///         # Ok(None)
///     }
///
///     async fn write(
///         &self,
///         id: &str,
///         payload: String,
///         lifetime: Duration,
///         _identity: &Identity,
///         write: Write,
///     ) -> laravel::Result<()> {
///         // For Write::Existing, `replace` session:{id} so a destroyed session stays destroyed.
///         // Otherwise, `set` it. Memcached expires it after the lifetime, so there's no garbage
///         // to collect...
///         # Ok(())
///     }
///
///     async fn destroy(&self, id: &str) -> laravel::Result<()> {
///         // delete session:{id}...
///         # Ok(())
///     }
/// }
/// ```
///
/// Payloads arrive serialized, and encrypted when `SESSION_ENCRYPT` is on. IDs are 40 ASCII letters
/// and digits, so they're safe to use in file names and keys.
pub trait SessionStore: Send + Sync + 'static {
    /// The payload of the session `id`. Returns `None` when the session is missing or has been
    /// idle longer than `lifetime`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read. A missing or expired session isn't an error.
    fn read(&self, id: &str, lifetime: Duration) -> impl Future<Output = Result<Option<String>>> + Send;

    /// Store a session's payload. Stores that expire data themselves may use `lifetime`. Stores
    /// that keep who a session belongs to may use `identity`, which describes the request that
    /// saves the session.
    ///
    /// `write` is [`Write::Existing`] when [`read`](Self::read) found the session at the start of
    /// the request. Another request may have destroyed the session since then, such as by logging
    /// out. If the store can write to a session only while it's still stored, it should do so, as
    /// the built-in stores do, so the destroyed session stays destroyed. For [`Write::New`], such
    /// as for a new or regenerated ID, the store creates the session or overwrites an expired copy.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Remove the session `id`, such as after its ID was regenerated.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written. A missing session isn't an error.
    fn destroy(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    /// Remove every session of the user whose ID is `user_id`, as [`Identity::user_id`] gives it,
    /// except the session `except`.
    ///
    /// Laravel calls this method after writing the current session when a user changes or resets
    /// their password. The default does nothing, for stores that can't find sessions by user. Those
    /// sessions stay stored, but they can't log the user in, because they hold the old password's
    /// fingerprint.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written. The request carries on.
    fn destroy_others(&self, user_id: &serde_json::Value, except: &str) -> impl Future<Output = Result<()>> + Send {
        let _ = (user_id, except);
        async { Ok(()) }
    }

    /// Remove sessions that have been idle longer than `lifetime`.
    /// [`StartSession`](super::StartSession) calls this method on the requests that the session
    /// config's lottery picks. The default does nothing, for stores that expire data themselves.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be cleaned. The request carries on.
    fn collect_garbage(&self, lifetime: Duration) -> impl Future<Output = Result<()>> + Send {
        let _ = lifetime;
        async { Ok(()) }
    }
}

/// Whether a [`SessionStore::write`] saves a session that the request read, or a new session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    /// The request read the session from the store, though another request may have destroyed
    /// the session since.
    Existing,
    /// The session is new, or has a regenerated ID, so the store hasn't seen it.
    New,
}

impl<S: SessionStore> SessionStore for Arc<S> {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        self.as_ref().read(id, lifetime).await
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> Result<()> {
        self.as_ref().write(id, payload, lifetime, identity, write).await
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.as_ref().destroy(id).await
    }

    async fn destroy_others(&self, user_id: &serde_json::Value, except: &str) -> Result<()> {
        self.as_ref().destroy_others(user_id, except).await
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.as_ref().collect_garbage(lifetime).await
    }
}

/// Who a session belongs to, as of the request that saves it: the client's IP address and user
/// agent, and the ID of the user logged in with the session.
///
/// Stores may keep this identity so users can see where they're signed in, as the `database`
/// driver does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    ip_address: Option<IpAddr>,
    user_agent: Option<String>,
    pub(super) user_id: Option<serde_json::Value>,
}

const USER_AGENT_LENGTH: usize = 500;

impl Identity {
    pub(super) fn from_request(request: &Request) -> Self {
        let user_agent = request.headers().get(http::header::USER_AGENT).map(|value| {
            String::from_utf8_lossy(value.as_bytes())
                .chars()
                .take(USER_AGENT_LENGTH)
                .collect()
        });

        Self {
            ip_address: Some(request.ip()),
            user_agent,
            user_id: None,
        }
    }

    /// The client's IP address, as [`Request::ip`] reports it. Returns `None` for an identity
    /// built without a request.
    pub fn ip_address(&self) -> Option<IpAddr> {
        self.ip_address
    }

    /// The client's `User-Agent` header, up to its first 500 characters. Returns `None` when the
    /// request has no such header.
    pub fn user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }

    /// The ID of the user logged in with the session through the
    /// [session guard](crate::auth::AuthConfig::session), as the ID serializes, such as a number or
    /// a string. Returns `None` for a guest.
    pub fn user_id(&self) -> Option<&serde_json::Value> {
        self.user_id.as_ref()
    }
}

/// Keeps each session in a file named by its ID. This store is the `file` driver.
#[derive(Debug, Clone)]
pub(super) struct FileStore {
    directory: PathBuf,
}

impl FileStore {
    /// Keep sessions in the directory, creating it when needed.
    pub(super) fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

impl SessionStore for FileStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        let path = self.directory.join(id);

        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            return Ok(None);
        };
        if metadata
            .modified()
            .map_or(true, |modified| is_expired(modified, lifetime))
        {
            return Ok(None);
        }

        Ok(tokio::fs::read_to_string(path).await.ok())
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        _lifetime: Duration,
        _identity: &Identity,
        write: Write,
    ) -> Result<()> {
        static WRITES: AtomicU64 = AtomicU64::new(0);

        // Only rewrite a session that's still stored, so a request in flight during a logout can't store it again...
        let path = self.directory.join(id);
        if write == Write::Existing && !tokio::fs::try_exists(&path).await? {
            return Ok(());
        }

        tokio::fs::create_dir_all(&self.directory).await?;

        // Rename a complete temporary file so concurrent readers never see a partial session...
        // Each write needs its own file so concurrent requests don't overwrite or rename each other's...
        let write = WRITES.fetch_add(1, Ordering::Relaxed);
        let temporary = self.directory.join(format!(".{id}.{}.{write}.tmp", std::process::id()));

        let written = match tokio::fs::write(&temporary, payload).await {
            Ok(()) => tokio::fs::rename(&temporary, path).await,
            Err(error) => Err(error),
        };
        if written.is_err() {
            let _ = tokio::fs::remove_file(&temporary).await;
        }

        Ok(written?)
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        match tokio::fs::remove_file(self.directory.join(id)).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.directory).await else {
            return Ok(());
        };

        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && !name.ends_with(".tmp") {
                continue;
            }

            let expired = entry
                .metadata()
                .await
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .is_some_and(|modified| is_expired(modified, lifetime));

            if expired {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }

        Ok(())
    }
}

fn is_expired(modified: SystemTime, lifetime: Duration) -> bool {
    crate::clock::system_now().duration_since(modified).unwrap_or_default() > lifetime
}

/// Keeps sessions in memory, for tests. This store is the `memory` driver.
///
/// Clones share the same sessions, and the sessions are lost when the process exits.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    sessions: Arc<Mutex<HashMap<String, Stored>>>,
}

/// A session in a [`MemoryStore`]: its payload, when it was written, and its user's ID.
#[derive(Debug)]
struct Stored {
    payload: String,
    written: SystemTime,
    user_id: Option<serde_json::Value>,
}

impl MemoryStore {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Stored>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SessionStore for MemoryStore {
    async fn read(&self, id: &str, lifetime: Duration) -> Result<Option<String>> {
        Ok(self
            .sessions()
            .get(id)
            .filter(|stored| !is_expired(stored.written, lifetime))
            .map(|stored| stored.payload.clone()))
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        _lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let mut sessions = self.sessions();
        if write == Write::Existing && !sessions.contains_key(id) {
            return Ok(());
        }

        let stored = Stored {
            payload,
            written: crate::clock::system_now(),
            user_id: identity.user_id().cloned(),
        };
        sessions.insert(id.to_owned(), stored);
        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.sessions().remove(id);
        Ok(())
    }

    async fn destroy_others(&self, user_id: &serde_json::Value, except: &str) -> Result<()> {
        self.sessions()
            .retain(|id, stored| id == except || stored.user_id.as_ref() != Some(user_id));
        Ok(())
    }

    async fn collect_garbage(&self, lifetime: Duration) -> Result<()> {
        self.sessions()
            .retain(|_, stored| !is_expired(stored.written, lifetime));
        Ok(())
    }
}

pub(super) trait ErasedStore: Send + Sync {
    fn read<'a>(&'a self, id: &'a str, lifetime: Duration) -> BoxFuture<'a, Result<Option<String>>>;
    fn write<'a>(
        &'a self,
        id: &'a str,
        payload: String,
        lifetime: Duration,
        identity: &'a Identity,
        write: Write,
    ) -> BoxFuture<'a, Result<()>>;
    fn destroy<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>>;
    fn destroy_others<'a>(&'a self, user_id: &'a serde_json::Value, except: &'a str) -> BoxFuture<'a, Result<()>>;
    fn collect_garbage(&self, lifetime: Duration) -> BoxFuture<'_, Result<()>>;
}

impl<S: SessionStore> ErasedStore for S {
    fn read<'a>(&'a self, id: &'a str, lifetime: Duration) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(SessionStore::read(self, id, lifetime))
    }

    fn write<'a>(
        &'a self,
        id: &'a str,
        payload: String,
        lifetime: Duration,
        identity: &'a Identity,
        write: Write,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(SessionStore::write(self, id, payload, lifetime, identity, write))
    }

    fn destroy<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(SessionStore::destroy(self, id))
    }

    fn destroy_others<'a>(&'a self, user_id: &'a serde_json::Value, except: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(SessionStore::destroy_others(self, user_id, except))
    }

    fn collect_garbage(&self, lifetime: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(SessionStore::collect_garbage(self, lifetime))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{FileStore, Identity, MemoryStore, SessionStore, Write};

    const HOUR: Duration = Duration::from_secs(3600);

    #[tokio::test]
    async fn memory_stores_keep_sessions_until_they_expire() {
        let store = MemoryStore::default();
        store
            .write("abc", "payload".to_owned(), HOUR, &Identity::default(), Write::New)
            .await
            .unwrap();

        assert_eq!(store.read("abc", HOUR).await.unwrap().as_deref(), Some("payload"));
        assert_eq!(store.read("abc", Duration::ZERO).await.unwrap(), None);
    }

    #[tokio::test]
    async fn memory_stores_destroy_and_collect_sessions() {
        let store = MemoryStore::default();
        store
            .write("kept", "{}".to_owned(), HOUR, &Identity::default(), Write::New)
            .await
            .unwrap();
        store
            .write("destroyed", "{}".to_owned(), HOUR, &Identity::default(), Write::New)
            .await
            .unwrap();
        store.destroy("destroyed").await.unwrap();

        assert_eq!(store.read("destroyed", HOUR).await.unwrap(), None);
        assert!(store.read("kept", HOUR).await.unwrap().is_some());

        store.collect_garbage(Duration::ZERO).await.unwrap();
        assert_eq!(store.read("kept", HOUR).await.unwrap(), None);
    }

    #[tokio::test]
    async fn memory_stores_destroy_a_users_other_sessions() {
        let store = MemoryStore::default();
        let user = |id: u64| Identity {
            user_id: Some(id.into()),
            ..Identity::default()
        };
        for (id, identity) in [
            ("current", user(7)),
            ("other", user(7)),
            ("someone", user(8)),
            ("guest", Identity::default()),
        ] {
            store
                .write(id, "{}".to_owned(), HOUR, &identity, Write::New)
                .await
                .unwrap();
        }

        store.destroy_others(&7.into(), "current").await.unwrap();

        assert_eq!(store.read("other", HOUR).await.unwrap(), None);
        for id in ["current", "someone", "guest"] {
            assert!(store.read(id, HOUR).await.unwrap().is_some(), "missing session `{id}`");
        }
    }

    #[tokio::test]
    async fn file_stores_round_trip_and_destroy_sessions() {
        let directory = std::env::temp_dir().join(format!("laravel-store-{}", std::process::id()));
        let store = FileStore::new(&directory);

        store
            .write("abc", "payload".to_owned(), HOUR, &Identity::default(), Write::New)
            .await
            .unwrap();
        assert_eq!(store.read("abc", HOUR).await.unwrap().as_deref(), Some("payload"));

        store.destroy("abc").await.unwrap();
        store.destroy("abc").await.unwrap();
        assert_eq!(store.read("abc", HOUR).await.unwrap(), None);

        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn file_stores_handle_concurrent_writes_to_a_session() {
        let directory = std::env::temp_dir().join(format!("laravel-store-concurrent-{}", std::process::id()));
        let store = FileStore::new(&directory);
        let payloads: Vec<String> = (0..8)
            .map(|writer| format!("payload {writer} {}", "x".repeat(4096)))
            .collect();

        for _ in 0..20 {
            let writes = payloads.iter().map(|payload| {
                let store = store.clone();
                let payload = payload.clone();
                tokio::spawn(async move {
                    store
                        .write("abc", payload, HOUR, &Identity::default(), Write::New)
                        .await
                })
            });

            for write in futures_util::future::join_all(writes).await {
                write.expect("the write doesn't panic").expect("the write succeeds");
            }

            let stored = store.read("abc", HOUR).await.unwrap().expect("a session");
            assert!(payloads.contains(&stored), "a write is stored whole");
        }

        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn garbage_collection_leaves_dotfiles_alone() {
        let directory = std::env::temp_dir().join(format!("laravel-store-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        for file in [".gitignore", "expired", ".expired.1.2.tmp"] {
            std::fs::write(directory.join(file), "").unwrap();
        }

        FileStore::new(&directory)
            .collect_garbage(Duration::ZERO)
            .await
            .unwrap();

        assert!(directory.join(".gitignore").exists());
        assert!(!directory.join("expired").exists());
        assert!(!directory.join(".expired.1.2.tmp").exists());
        let _ = std::fs::remove_dir_all(directory);
    }
}
