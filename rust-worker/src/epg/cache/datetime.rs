//! `EpgCacheService::parseXmltvDateTime()`: the first run of 8 to 14 digits (an even count),
//! right-padded with zeros to `YYYYMMDDhhmmss`, plus an optional `+hhmm` offset (UTC when
//! absent), as `Carbon::parse()` reads them. Carbon rolls some out-of-range fields over
//! (month 0, day 0 to 31, hour 24, second 60) and rejects the rest; so does this.

use laravel::time::civil::Date;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};

/// Unix seconds, or `None` when the editor's parser returns null.
pub fn parse(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let run = bytes[start..].iter().take_while(|byte| byte.is_ascii_digit()).count();

    // The regex is greedy and unanchored: the first digit run of at least 8 digits wins,
    // capped at 14 (a longer run's first 14 digits match). Shorter runs are skipped.
    let (digits, rest) = if run >= 8 {
        let length = run.min(14);
        (&value[start..start + length], &value[start + length..])
    } else {
        let next = start + run;
        return parse(&value[next..]).filter(|_| next < value.len());
    };
    if digits.len() % 2 != 0 {
        return None;
    }

    let padded = format!("{digits:0<14}");
    let field = |range: std::ops::Range<usize>| padded[range].parse::<i64>().unwrap_or(0);
    let (year, month, day) = (field(0..4), field(4..6), field(6..8));
    let (hour, minute, second) = (field(8..10), field(10..12), field(12..14));

    if month > 12 || day > 31 || hour > 24 || minute > 59 || second > 60 {
        return None;
    }

    let offset_seconds = match offset(rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C'])) {
        Some(Ok(seconds)) => seconds,
        Some(Err(())) => return None,
        None => 0,
    };

    let date = Date::new(year as i16, 1, 1).ok()?;
    let date = date.checked_add((month - 1).months()).ok()?;
    let date = date.checked_add((day - 1).days()).ok()?;
    let midnight = date.to_zoned_datetime(TimeZone::UTC).ok()?.timestamp().as_second();

    Some(midnight + hour * 3600 + minute * 60 + second - offset_seconds)
}

/// `([+-]\d{4})?` right after the digits (and optional whitespace). `Some(Err)` when Carbon
/// would reject it: offset hours above 24 or minutes above 59.
fn offset(rest: &str) -> Option<Result<i64, ()>> {
    let bytes = rest.as_bytes();
    if bytes.len() < 5 || !matches!(bytes[0], b'+' | b'-') || !bytes[1..5].iter().all(u8::is_ascii_digit) {
        return None;
    }

    let hours: i64 = rest[1..3].parse().ok()?;
    let minutes: i64 = rest[3..5].parse().ok()?;
    if hours > 24 || minutes > 59 {
        return Some(Err(()));
    }

    let seconds = hours * 3600 + minutes * 60;
    Some(Ok(if bytes[0] == b'-' { -seconds } else { seconds }))
}

/// The editor's per-day bucket: `Y-m-d` of the instant in the app timezone.
pub fn local_date(unix: i64, timezone: &TimeZone) -> Option<String> {
    let date = Timestamp::from_second(unix)
        .ok()?
        .to_zoned_datetime(timezone.clone())
        .date();

    Some(format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(value: &str) -> Option<String> {
        parse(value).map(|unix| Timestamp::from_second(unix).unwrap().to_string())
    }

    #[test]
    fn parses_xmltv_timestamps() {
        assert_eq!(iso("20260101120000 +0000").as_deref(), Some("2026-01-01T12:00:00Z"));
        assert_eq!(iso("20260101120000 +0530").as_deref(), Some("2026-01-01T06:30:00Z"));
        assert_eq!(iso("20260101120000-0500").as_deref(), Some("2026-01-01T17:00:00Z"));
        assert_eq!(iso("20260101120000").as_deref(), Some("2026-01-01T12:00:00Z"));
        assert_eq!(iso("202601011200 +0100").as_deref(), Some("2026-01-01T11:00:00Z"));
        assert_eq!(iso("20260101").as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(iso("2026010112 +0000").as_deref(), Some("2026-01-01T12:00:00Z"));
    }

    #[test]
    fn rolls_over_and_rejects_like_carbon() {
        // Expectations from Carbon::parse() on PHP 8.4
        assert_eq!(iso("20260231100000 +0000").as_deref(), Some("2026-03-03T10:00:00Z"));
        assert_eq!(iso("20260010000000 +0000").as_deref(), Some("2025-12-10T00:00:00Z"));
        assert_eq!(iso("20260100000000 +0000").as_deref(), Some("2025-12-31T00:00:00Z"));
        assert_eq!(iso("20260101240000 +0000").as_deref(), Some("2026-01-02T00:00:00Z"));
        assert_eq!(iso("20260101120060 +0000").as_deref(), Some("2026-01-01T12:01:00Z"));
        assert_eq!(iso("20261301000000 +0000"), None);
        assert_eq!(iso("20260101250000 +0000"), None);
        assert_eq!(iso("20260101126000 +0000"), None);
        assert_eq!(iso("20260101120061 +0000"), None);
        assert_eq!(iso("20260132000000 +0000"), None);
        assert_eq!(iso("20260101120000 +2500"), None);
        assert_eq!(iso("20260101120000 +0060"), None);
        assert_eq!(parse("20260101120000 +2400"), parse("20251231120000 +0000"));
    }

    #[test]
    fn rejects_odd_digit_counts_and_short_values() {
        assert_eq!(iso("202601011"), None);
        assert_eq!(iso("2026011"), None);
        assert_eq!(iso("not a date"), None);
        assert_eq!(
            iso("ab 12 20260101120000 +0000").as_deref(),
            Some("2026-01-01T12:00:00Z")
        );
    }

    #[test]
    fn buckets_by_the_app_timezone_day() {
        let denver = TimeZone::get("America/Denver").unwrap();
        let unix = parse("20260102030000 +0000").unwrap();

        assert_eq!(local_date(unix, &denver).as_deref(), Some("2026-01-01"));
        assert_eq!(local_date(unix, &TimeZone::UTC).as_deref(), Some("2026-01-02"));
    }
}
