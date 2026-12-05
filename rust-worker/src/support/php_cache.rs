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
    let editor = crate::config::editor();
    let redis_prefix = editor.redis_prefix.unwrap_or_else(|| "m3u_editor_database_".into());
    let cache_prefix = match editor.cache_prefix {
        Some(prefix) if prefix == "(empty)" => String::new(),
        Some(prefix) => prefix,
        None => format!(
            "{}_cache_",
            crate::support::strings::slug(&laravel::config().app.name).replace('-', "_")
        ),
    };
    format!("{redis_prefix}{cache_prefix}{name}")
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

    /// `RateLimiter::availableIn()`: seconds until the timer runs out.
    pub async fn available_in(name: &str, now: Timestamp) -> i64 {
        let available_at = integer(&format!("{name}:timer")).await.unwrap_or(0);
        (available_at - now.as_second()).max(0)
    }
}
