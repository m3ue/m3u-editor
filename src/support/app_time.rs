//! Time as the PHP editor sees it.
//!
//! The editor's app timezone comes from `TZ` or its General Settings, so it sends its
//! `date_default_timezone_get()` with each job. It stores `timestamp without time zone`
//! columns in that timezone, while Laravel for Rust always writes UTC, so rows both sides
//! write need the editor's wall-clock time passed explicitly.

use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;

/// The editor's timezone from a job payload, else `APP_TIMEZONE`/`TZ`, else UTC.
pub fn timezone(name: Option<&str>) -> TimeZone {
    let from_env = || {
        ["APP_TIMEZONE", "TZ"]
            .iter()
            .filter_map(|variable| std::env::var(variable).ok())
            .find(|name| !name.is_empty())
    };

    name.map(str::to_string)
        .filter(|name| !name.is_empty())
        .or_else(from_env)
        .and_then(|name| TimeZone::get(&name).ok())
        .unwrap_or(TimeZone::UTC)
}

/// The current instant: the application's clock (`laravel::now()`), or `PARITY_NOW` (an
/// RFC 3339 instant) so the parity suites can run both apps at the same moment. The
/// container never sets it.
pub fn instant() -> Timestamp {
    static PINNED: std::sync::OnceLock<Option<Timestamp>> = std::sync::OnceLock::new();
    PINNED
        .get_or_init(|| std::env::var("PARITY_NOW").ok().and_then(|value| value.parse().ok()))
        .unwrap_or_else(|| laravel::now().timestamp())
}

/// Now, as the editor would write it into a `timestamp without time zone` column.
pub fn now(timezone: &TimeZone) -> Timestamp {
    wall_clock(instant(), timezone)
}

/// `now()->toIso8601String()`: `2026-12-02T19:36:07-07:00` in the editor's timezone.
pub fn iso8601(timezone: &TimeZone) -> String {
    instant()
        .to_zoned_datetime(timezone.clone())
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

/// `(int) date('Y')` in the worker's timezone (`APP_TIMEZONE`/`TZ`).
pub fn current_year() -> i64 {
    i64::from(instant().to_zoned_datetime(timezone(None)).year())
}

/// The instant whose UTC reading equals `at`'s wall-clock time in `zone`.
pub fn wall_clock(at: Timestamp, zone: &TimeZone) -> Timestamp {
    at.to_zoned_datetime(zone.clone())
        .datetime()
        .to_zoned_datetime(TimeZone::UTC)
        .map(|local| local.timestamp())
        .unwrap_or(at)
}

/// The instant a wall-clock reading (a `timestamp without time zone` column read as UTC)
/// names in `zone`: Carbon's `->timestamp` for a column the editor wrote.
pub fn from_wall_clock(at: Timestamp, zone: &TimeZone) -> Timestamp {
    at.to_zoned_datetime(TimeZone::UTC)
        .datetime()
        .to_zoned_datetime(zone.clone())
        .map(|local| local.timestamp())
        .unwrap_or(at)
}

/// A timestamp to the second, as the editor's `timestamp(0)` columns store it (PHP formats
/// a Carbon without its microseconds).
pub fn to_second(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second()).unwrap_or(at)
}

/// `at` as a `timestamp(0)` column stores it: `zone`'s wall clock to the second, bound as
/// a civil date and time.
pub fn column(at: Timestamp, zone: &TimeZone) -> DateTime {
    to_second(at).to_zoned_datetime(zone.clone()).datetime()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts_to_the_editor_wall_clock() {
        let at: Timestamp = "2026-12-02T18:04:49Z".parse().unwrap();
        let denver = TimeZone::get("America/Denver").unwrap();

        assert_eq!(wall_clock(at, &denver).to_string(), "2026-12-02T11:04:49Z");
        assert_eq!(wall_clock(at, &TimeZone::UTC), at);
    }

    #[test]
    fn prefers_the_payload_timezone() {
        assert_eq!(
            timezone(Some("America/Denver")),
            TimeZone::get("America/Denver").unwrap()
        );
        assert_eq!(timezone(Some("Not/AZone")), TimeZone::UTC);
    }
}
