//! Timestamps as the PHP editor writes them.
//!
//! The editor stores `timestamp without time zone` columns in its `APP_TIMEZONE` (from `TZ`),
//! while Laravel for Rust always writes UTC. Rows both sides write must agree, so the worker
//! passes the editor's wall-clock time explicitly.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

pub fn now() -> Timestamp {
    wall_clock(Timestamp::now(), &app_timezone())
}

fn app_timezone() -> TimeZone {
    ["APP_TIMEZONE", "TZ"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|name| !name.is_empty())
        .and_then(|name| TimeZone::get(&name).ok())
        .unwrap_or(TimeZone::UTC)
}

/// The instant whose UTC reading equals `at`'s wall-clock time in `zone`.
fn wall_clock(at: Timestamp, zone: &TimeZone) -> Timestamp {
    at.to_zoned_datetime(zone.clone())
        .datetime()
        .to_zoned_datetime(TimeZone::UTC)
        .map(|local| local.timestamp())
        .unwrap_or(at)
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
}
