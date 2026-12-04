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
