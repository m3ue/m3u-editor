//! Entries in the editor's own cache (its `redis` store), for state both apps share while the
//! editor still runs: keys under its Redis and cache prefixes, values in PHP's `serialize()`
//! form. Only the shapes the worker shares are handled.

use laravel::redis::{self, client::AsyncCommands};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

/// The connection to the editor's cache database (`REDIS_CACHE_DB`).
pub const CONNECTION: &str = "editor_cache";

/// The full Redis key for a cache key: the Redis prefix (`REDIS_PREFIX`), then the cache
/// prefix (`CACHE_PREFIX`, else the app name's slug and `_cache_`).
fn key(name: &str) -> String {
    let redis_prefix = crate::config::editor()
        .redis_prefix
        .unwrap_or_else(|| "m3u_editor_database_".into());
    format!("{redis_prefix}{}{name}", cache_prefix())
}

/// `config('cache.prefix')`: `CACHE_PREFIX`, else the app name's slug and `_cache_`.
fn cache_prefix() -> String {
    match crate::config::editor().cache_prefix {
        Some(prefix) if prefix == "(empty)" => String::new(),
        Some(prefix) => prefix,
        None => format!(
            "{}_cache_",
            crate::support::strings::slug(&laravel::config().app.name).replace('-', "_")
        ),
    }
}

/// The editor's `database` cache store (the `cache` table), which survives restarts where its
/// Redis may not.
pub mod database {
    use laravel::db::{self, Values, col};

    /// `Cache::store('database')->has($key)`: an entry that hasn't expired.
    pub async fn has(name: &str) -> laravel::Result<bool> {
        db::table("cache")
            .filter(col("key").eq(format!("{}{name}", super::cache_prefix())) & col("expiration").gt(now()))
            .exists()
            .await
    }

    /// `Cache::store('database')->put($key, $value, $seconds)`.
    pub async fn put(name: &str, value: &serde_json::Value, seconds: i64) -> laravel::Result<()> {
        db::table("cache")
            .upsert(
                Values::new()
                    .set("key", format!("{}{name}", super::cache_prefix()))
                    .set("value", crate::support::php_serialize::serialize(value))
                    .set("expiration", now() + seconds),
                ["key"],
                ["value", "expiration"],
            )
            .await?;
        Ok(())
    }

    fn now() -> i64 {
        laravel::now().timestamp().as_second()
    }
}

/// A cached Carbon instant (`Cache::get($key)` holding a `CarbonImmutable`), or `None`.
pub async fn get_instant(name: &str) -> Option<Timestamp> {
    let mut connection = redis::connection(CONNECTION).ok()?;
    let value: Option<Vec<u8>> = AsyncCommands::get(&mut connection, key(name)).await.ok()?;
    parse_carbon(&String::from_utf8_lossy(&value?))
}

/// `Cache::put($key, $instant, $instant)`: the instant, kept until it passes.
pub async fn put_instant(name: &str, at: Timestamp, now: Timestamp) {
    let seconds = (at.as_second() - now.as_second()).max(1) as u64;
    let Ok(mut connection) = redis::connection(CONNECTION) else {
        return;
    };
    let _: Result<(), _> = AsyncCommands::set_ex(&mut connection, key(name), serialize_carbon(at), seconds).await;
}

/// `serialize(CarbonImmutable)` in UTC.
fn serialize_carbon(at: Timestamp) -> String {
    let date = at
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S.%6f")
        .to_string();
    format!(
        "O:25:\"Carbon\\CarbonImmutable\":3:{{s:4:\"date\";s:26:\"{date}\";s:13:\"timezone_type\";i:3;s:8:\"timezone\";s:3:\"UTC\";}}"
    )
}

/// A serialized Carbon's instant: its `date` read in its `timezone`.
fn parse_carbon(serialized: &str) -> Option<Timestamp> {
    let field = |name: &str| -> Option<String> {
        let marker = format!("s:{}:\"{name}\";", name.len());
        let rest = &serialized[serialized.find(&marker)? + marker.len()..];
        if let Some(rest) = rest.strip_prefix("s:") {
            let (length, rest) = rest.split_once(':')?;
            let length: usize = length.parse().ok()?;
            let value = rest.strip_prefix('"')?;
            return value.get(..length).map(str::to_owned);
        }
        let rest = rest.strip_prefix("i:")?;
        Some(rest[..rest.find(';')?].to_owned())
    };
    let date = field("date")?;
    let zone = field("timezone").unwrap_or_else(|| "UTC".into());
    let local: laravel::time::civil::DateTime = date.get(..19)?.replace(' ', "T").parse().ok()?;
    let timezone = if zone.starts_with('+') || zone.starts_with('-') {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let (hours, minutes) = zone[1..].split_once(':').unwrap_or((&zone[1..], "0"));
        let seconds = sign * (hours.parse::<i32>().ok()? * 3600 + minutes.parse::<i32>().ok()? * 60);
        TimeZone::fixed(laravel::time::tz::Offset::from_seconds(seconds).ok()?)
    } else {
        TimeZone::get(&zone).ok()?
    };
    local.to_zoned_datetime(timezone).ok().map(|zoned| zoned.timestamp())
}

/// `Cache::get($key)`: the unserialized value (a number the store kept unserialized reads as
/// its text, as PHP's does), or `None` when missing or unreadable.
pub async fn get(name: &str) -> Option<serde_json::Value> {
    let mut connection = redis::connection(CONNECTION).ok()?;
    let value: Option<Vec<u8>> = AsyncCommands::get(&mut connection, key(name)).await.ok()?;
    decode(&value?)
}

fn decode(bytes: &[u8]) -> Option<serde_json::Value> {
    let text = String::from_utf8_lossy(bytes);
    if crate::support::numbers::numeric(&text).is_some() {
        return Some(serde_json::Value::String(text.into_owned()));
    }
    crate::support::php_serialize::unserialize(&text)
}

/// `Cache::many($keys)`: each key's value, in order, read in one round trip.
pub async fn many(names: &[String]) -> Vec<Option<serde_json::Value>> {
    if names.is_empty() {
        return Vec::new();
    }
    let Ok(mut connection) = redis::connection(CONNECTION) else {
        return vec![None; names.len()];
    };
    let keys: Vec<String> = names.iter().map(|name| key(name)).collect();
    let values: Vec<Option<Vec<u8>>> = redis::client::cmd("MGET")
        .arg(&keys)
        .query_async(&mut connection)
        .await
        .unwrap_or_else(|_| vec![None; names.len()]);
    values
        .into_iter()
        .map(|value| value.and_then(|bytes| decode(&bytes)))
        .collect()
}

/// `Cache::pull($key)`: the value, removed in the same step so only one request gets it.
pub async fn pull(name: &str) -> Option<serde_json::Value> {
    let connection = redis::connection(CONNECTION).ok()?;
    let value: Option<Vec<u8>> = connection
        .eval("local value = redis.call('get', KEYS[1]) redis.call('del', KEYS[1]) return value")
        .key(key(name))
        .await
        .ok()?;
    decode(&value?)
}

/// `Cache::has($key)`.
pub async fn has(name: &str) -> bool {
    get(name).await.is_some()
}

/// `Cache::put($key, $value, $seconds)`: serialized, numbers as their text; a lifetime that
/// isn't positive forgets the key instead.
pub async fn put(name: &str, value: &serde_json::Value, seconds: i64) {
    let Ok(mut connection) = redis::connection(CONNECTION) else {
        return;
    };
    if seconds <= 0 {
        let _: Result<(), _> = AsyncCommands::del(&mut connection, key(name)).await;
        return;
    }
    let stored = match value {
        serde_json::Value::Number(number) => number.to_string(),
        other => crate::support::php_serialize::serialize(other),
    };
    let _: Result<(), _> = AsyncCommands::set_ex(&mut connection, key(name), stored, seconds as u64).await;
}

/// `Cache::add($key, $number, $seconds)` of a number: set only when missing, and whether it
/// was (an unreachable cache reads as not set).
pub async fn add_number(name: &str, value: i64, seconds: i64) -> bool {
    let Ok(connection) = redis::connection(CONNECTION) else {
        return false;
    };
    let added: Result<Option<String>, _> = connection
        .eval("return redis.call('exists',KEYS[1])<1 and redis.call('setex',KEYS[1],ARGV[2],ARGV[1])")
        .key(key(name))
        .arg(value)
        .arg(seconds.max(1))
        .await;
    matches!(added, Ok(Some(_)))
}

/// `Cache::increment($key, $by)`: the new count.
pub async fn increment(name: &str, by: i64) -> i64 {
    match redis::connection(CONNECTION) {
        Ok(mut connection) => AsyncCommands::incr(&mut connection, key(name), by).await.unwrap_or(by),
        Err(_) => by,
    }
}

/// `Cache::deleteMultiple($keys)`.
pub async fn forget_many(names: &[String]) {
    if names.is_empty() {
        return;
    }
    let Ok(mut connection) = redis::connection(CONNECTION) else {
        return;
    };
    let keys: Vec<String> = names.iter().map(|name| key(name)).collect();
    let _: Result<(), _> = AsyncCommands::del(&mut connection, keys).await;
}

/// `Cache::lock($name, $seconds)`: the editor's cache lock (on its default Redis connection,
/// under the cache prefix), so the two apps never hold one at once.
pub struct CacheLock {
    key: String,
    owner: String,
}

impl CacheLock {
    /// `->block($wait)`: tries every 250ms for up to `wait_seconds`, `None` when it timed out.
    pub async fn block(name: &str, seconds: u64, wait_seconds: u64) -> Option<Self> {
        let key = key(name);
        let owner = laravel::str::random(16);
        let started = std::time::Instant::now();
        loop {
            let acquired: bool = redis::default_connection()
                .ok()?
                .eval("return redis.call('set', KEYS[1], ARGV[1], 'EX', ARGV[2], 'NX') and 1 or 0")
                .key(&key)
                .arg(&owner)
                .arg(seconds)
                .await
                .unwrap_or(false);
            if acquired {
                return Some(Self { key, owner });
            }
            if started.elapsed().as_millis() as u64 + 250 >= wait_seconds * 1000 {
                return None;
            }
            laravel::task::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    /// `->get()`: the lock when it's free now, without waiting.
    pub async fn try_acquire(name: &str, seconds: u64) -> Option<Self> {
        let key = key(name);
        let owner = laravel::str::random(16);
        let acquired: bool = redis::default_connection()
            .ok()?
            .eval("return redis.call('set', KEYS[1], ARGV[1], 'EX', ARGV[2], 'NX') and 1 or 0")
            .key(&key)
            .arg(&owner)
            .arg(seconds)
            .await
            .unwrap_or(false);
        acquired.then_some(Self { key, owner })
    }

    /// `Cache::restoreLock($name, $owner)`: a lock another process took, to release it.
    pub fn restore(name: &str, owner: impl Into<String>) -> Self {
        Self {
            key: key(name),
            owner: owner.into(),
        }
    }

    /// `->owner()`: the token that releases it.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// `->forceRelease()`: whoever holds it.
    pub async fn force_release(name: &str) {
        if let Ok(connection) = redis::default_connection() {
            let _: Result<(), _> = connection
                .eval("return redis.call('del', KEYS[1])")
                .key(key(name))
                .await;
        }
    }

    /// `->release()`: only while this process still owns it.
    pub async fn release(self) {
        if let Ok(connection) = redis::default_connection() {
            let _: Result<(), _> = connection
                .eval(
                    "if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) else return 0 end",
                )
                .key(&self.key)
                .arg(&self.owner)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_and_writes_carbon() {
        let at: laravel::time::Timestamp = "2026-12-04T18:30:00Z".parse().unwrap();
        let serialized = super::serialize_carbon(at);
        assert_eq!(super::parse_carbon(&serialized), Some(at));
        let denver = "O:25:\"Carbon\\CarbonImmutable\":3:{s:4:\"date\";s:26:\"2026-12-04 11:30:00.000000\";s:13:\"timezone_type\";i:3;s:8:\"timezone\";s:14:\"America/Denver\";}";
        assert_eq!(super::parse_carbon(denver), Some(at));
    }
}

/// Laravel's `RateLimiter` on the editor's cache, where its counters and timers are plain
/// integers (`RedisStore` stores numbers unserialized).
pub mod rate_limiter {
    use super::{CONNECTION, key};
    use laravel::redis::{self, client::AsyncCommands};
    use laravel::time::Timestamp;

    async fn integer(name: &str) -> Option<i64> {
        let mut connection = redis::connection(CONNECTION).ok()?;
        let value: Option<String> = AsyncCommands::get(&mut connection, key(name)).await.ok()?;
        value?.trim().parse().ok()
    }

    /// `RateLimiter::tooManyAttempts()`: the attempts reached the limit while the timer runs
    /// (an expired timer resets them).
    pub async fn too_many_attempts(name: &str, max_attempts: i64) -> bool {
        if integer(name).await.unwrap_or(0) < max_attempts {
            return false;
        }
        if integer(&format!("{name}:timer")).await.is_some() {
            return true;
        }
        if let Ok(mut connection) = redis::connection(CONNECTION) {
            let _: Result<(), _> = AsyncCommands::del(&mut connection, key(name)).await;
        }
        false
    }

    /// `RateLimiter::hit()`: the timer and counter added for the decay when missing, then
    /// counted.
    pub async fn hit(name: &str, decay_seconds: u64, now: Timestamp) {
        let Ok(mut connection) = redis::connection(CONNECTION) else {
            return;
        };
        // `Cache::add()`: set only when missing
        let add = "return redis.call('exists',KEYS[1])<1 and redis.call('setex',KEYS[1],ARGV[2],ARGV[1])";
        let available_at = now.as_second() + decay_seconds as i64;
        let _: Result<Option<String>, _> = connection
            .eval(add)
            .key(key(&format!("{name}:timer")))
            .arg(available_at)
            .arg(decay_seconds)
            .await;
        let added: Option<String> = connection
            .eval(add)
            .key(key(name))
            .arg(0)
            .arg(decay_seconds)
            .await
            .ok()
            .flatten();
        let hits: i64 = AsyncCommands::incr(&mut connection, key(name), 1).await.unwrap_or(0);
        if added.is_none() && hits == 1 {
            let _: Result<(), _> = AsyncCommands::set_ex(&mut connection, key(name), 1, decay_seconds).await;
        }
    }

    /// `RateLimiter::clear()`: the attempts and their timer forgotten.
    pub async fn clear(name: &str) {
        if let Ok(mut connection) = redis::connection(CONNECTION) {
            let _: Result<(), _> =
                AsyncCommands::del(&mut connection, &[key(name), key(&format!("{name}:timer"))]).await;
        }
    }

    /// `RateLimiter::availableIn()`: seconds until the timer runs out.
    pub async fn available_in(name: &str, now: Timestamp) -> i64 {
        let available_at = integer(&format!("{name}:timer")).await.unwrap_or(0);
        (available_at - now.as_second()).max(0)
    }
}

/// `RateLimiter::tooManyAttempts($key, $maxAttempts)`, then `availableIn($key)`: the seconds
/// to wait before the next attempt, or none. The counter and its `:timer` are plain numbers
/// (the Redis store leaves numeric values unserialized).
pub async fn rate_limiter_wait(name: &str, max_attempts: i64) -> Option<u64> {
    let mut connection = redis::connection(CONNECTION).ok()?;
    let attempts: Option<i64> = AsyncCommands::get(&mut connection, key(name)).await.ok()?;
    if attempts.unwrap_or(0) < max_attempts {
        return None;
    }
    let timer: Option<i64> = AsyncCommands::get(&mut connection, key(&format!("{name}:timer")))
        .await
        .ok()?;
    let Some(available_at) = timer else {
        // `resetAttempts()`: the window passed
        let _: Result<(), _> = AsyncCommands::del(&mut connection, key(name)).await;
        return None;
    };
    let seconds = available_at - crate::support::app_time::instant().as_second();
    (seconds > 0).then_some(seconds as u64)
}

/// `RateLimiter::hit($key, $decaySeconds)`.
pub async fn rate_limiter_hit(name: &str, decay_seconds: u64) {
    let Ok(mut connection) = redis::connection(CONNECTION) else {
        return;
    };
    // `Cache::add()`: the Redis store's own script, so an existing key keeps its expiry
    let add = "return redis.call('exists',KEYS[1])<1 and redis.call('setex',KEYS[1],ARGV[2],ARGV[1])";
    let available_at = crate::support::app_time::instant().as_second() + decay_seconds as i64;
    let _: Result<Option<String>, _> = connection
        .eval(add)
        .key(key(&format!("{name}:timer")))
        .arg(available_at)
        .arg(decay_seconds)
        .await;
    let added: Option<String> = connection
        .eval(add)
        .key(key(name))
        .arg(0)
        .arg(decay_seconds)
        .await
        .ok()
        .flatten();
    let Ok(hits) = AsyncCommands::incr::<_, _, i64>(&mut connection, key(name), 1).await else {
        return;
    };
    if added.is_none() && hits == 1 {
        let _: Result<(), _> = AsyncCommands::set_ex(&mut connection, key(name), 1, decay_seconds).await;
    }
}
