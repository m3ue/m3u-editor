//! Reading provider answers the way PHP reads them once decoded into arrays: `$a['k'] ?? null`,
//! `is_array()`, `(array)` casts, and the instants providers send.

use laravel::time::Timestamp;
use laravel::time::civil;
use laravel::time::tz::TimeZone;
use serde_json::Value;

/// `$value[$key] ?? null`: a list reads by index.
pub fn get<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    match value? {
        Value::Object(map) => map.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    }
    .filter(|value| !value.is_null())
}

/// `$value[$a][$b]... ?? null`.
pub fn path<'a>(value: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(value?, |value, key| get(Some(value), key))
}

/// `is_array($value)`.
pub fn is_array(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Array(_) | Value::Object(_)))
}

/// `is_array($value) ? $value : null`.
pub fn array(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| value.is_array() || value.is_object())
}

/// `(array) $value`: an array's values, a scalar as the only one, nothing for null.
pub fn items(value: Option<&Value>) -> Vec<&Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        Some(scalar) => vec![scalar],
    }
}

/// `CarbonImmutable::parse($raw, 'UTC')->utc()` for the instants providers send: a date,
/// optionally with a time (seconds and fractions optional) and a `Z` or offset. Anything
/// else is unreadable (`None`).
pub fn parse_instant(raw: &str) -> Option<Timestamp> {
    let raw = raw.trim();
    let (date, rest) = raw.split_at(raw.len().min(10));
    let date: civil::Date = date.parse().ok()?;
    let rest = rest.strip_prefix(['T', ' ', 't']).unwrap_or(rest);
    let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let clock = clock.trim();
    let time = if clock.is_empty() {
        civil::Time::midnight()
    } else {
        let mut parts = clock.split(':');
        let hour: i8 = parts.next()?.parse().ok()?;
        let minute: i8 = parts.next()?.parse().ok()?;
        let (second, nanos) = match parts.next() {
            Some(seconds) => {
                let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
                let digits: String = fraction.chars().chain(std::iter::repeat('0')).take(9).collect();
                (whole.parse().ok()?, digits.parse().unwrap_or(0))
            }
            None => (0, 0),
        };
        if parts.next().is_some() {
            return None;
        }
        civil::Time::new(hour, minute, second, nanos).ok()?
    };
    let local = date.to_datetime(time);
    let zone = zone.trim();
    let timezone = match zone {
        "" | "Z" | "z" => TimeZone::UTC,
        offset => {
            let sign: i32 = if offset.starts_with('-') { -1 } else { 1 };
            let digits = offset[1..].replace(':', "");
            if digits.len() != 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let seconds = sign * (digits[..2].parse::<i32>().ok()? * 3600 + digits[2..].parse::<i32>().ok()? * 60);
            TimeZone::fixed(laravel::time::tz::Offset::from_seconds(seconds).ok()?)
        }
    };
    local.to_zoned_datetime(timezone).ok().map(|zoned| zoned.timestamp())
}

/// `toIso8601ZuluString()`: `2026-12-01T14:23:45Z`.
pub fn zulu(at: Timestamp) -> String {
    at.to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// The start of an instant's UTC day.
pub fn start_of_day(at: Timestamp) -> Timestamp {
    let date = at.to_zoned_datetime(TimeZone::UTC).date();
    date.to_datetime(civil::Time::midnight())
        .to_zoned_datetime(TimeZone::UTC)
        .map(|zoned| zoned.timestamp())
        .unwrap_or(at)
}

/// `format('Ymd')` in UTC.
pub fn ymd(at: Timestamp) -> String {
    at.to_zoned_datetime(TimeZone::UTC).strftime("%Y%m%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_provider_instants() {
        let at = |text: &str| parse_instant(text).map(zulu);
        assert_eq!(at("2026-11-04T00:00Z").as_deref(), Some("2026-11-04T00:00:00Z"));
        assert_eq!(at("2026-11-04T19:30:15Z").as_deref(), Some("2026-11-04T19:30:15Z"));
        assert_eq!(at("2026-11-04 19:30:00").as_deref(), Some("2026-11-04T19:30:00Z"));
        assert_eq!(at("2026-11-04T19:30:00+02:00").as_deref(), Some("2026-11-04T17:30:00Z"));
        assert_eq!(at("2026-11-04").as_deref(), Some("2026-11-04T00:00:00Z"));
        assert_eq!(at("soon"), None);
    }

    #[test]
    fn reads_like_php_arrays() {
        let value = json!({"a": [{"b": 1}], "s": "x"});
        assert_eq!(path(Some(&value), &["a", "0", "b"]), Some(&json!(1)));
        assert_eq!(items(get(Some(&value), "s")), vec![&json!("x")]);
        assert!(items(get(Some(&value), "missing")).is_empty());
    }
}
