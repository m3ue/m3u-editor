//! A Redis lock (`SET NX PX`, released only by its owner), for work that must not overlap
//! itself, such as two rebuilds of one EPG's cache. It lives in Redis directly, rather than
//! in the framework's cache store, whose default `database` driver would need its own tables.

use laravel::{redis, str};

pub struct RedisLock {
    key: String,
    owner: String,
}

impl RedisLock {
    /// Takes the lock for up to `ttl_seconds`, or `None` when someone else holds it.
    /// The key goes under the editor's Redis prefix (`REDIS_PREFIX`), which each test's
    /// application has its own of, since the ids in these keys repeat from one test database to
    /// the next.
    pub async fn acquire(key: impl Into<String>, ttl_seconds: u64) -> laravel::Result<Option<Self>> {
        let prefix = crate::config::editor()
            .redis_prefix
            .unwrap_or_else(|| "m3u_editor_database_".into());
        let key = format!("{prefix}{}", key.into());
        let owner = str::uuid().to_string();
        let acquired: bool = redis::default_connection()?
            .eval("return redis.call('set', KEYS[1], ARGV[1], 'NX', 'PX', ARGV[2]) and 1 or 0")
            .key(&key)
            .arg(&owner)
            .arg(ttl_seconds * 1000)
            .await?;

        Ok(acquired.then_some(Self { key, owner }))
    }

    pub async fn release(self) -> laravel::Result<()> {
        let () = redis::default_connection()?
            .eval("if redis.call('get', KEYS[1]) == ARGV[1] then redis.call('del', KEYS[1]) end")
            .key(&self.key)
            .arg(&self.owner)
            .await?;

        Ok(())
    }
}
