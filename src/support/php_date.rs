//! The formats PHP's date parser (`strtotime()`, under `Carbon::parse()`) reads beyond ISO
//! 8601: American `m/d/Y` and `Y/m/d` dates, day-first `d-m-Y` and `d.m.Y`, `@` timestamps,
//! the day words (`today`, `tomorrow`, `yesterday`, `midnight`, `noon`) and relative offsets
//! (`+1 day`, `2 hours ago`). A time may follow a date (`H:i`, `H:i:s`, with `am`/`pm`).

use std::sync::LazyLock;

use laravel::time::civil::{self, Date, Time};
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use regex::Regex;

/// The text read in `timezone` at `now`, `None` where PHP's parser fails too (or reads it in
/// a way this doesn't cover).
pub fn parse(text: &str, now: &ZonedDateTime, timezone: &TimeZone) -> Option<ZonedDateTime> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(seconds) = text.strip_prefix('@') {
        let seconds: i64 = seconds.parse().ok()?;
        return Some(Timestamp::from_second(seconds).ok()?.to_zoned_datetime(TimeZone::UTC));
    }
    if let Some(at) = dated(&text, timezone) {
        return Some(at);
    }
    relative(&text, now)
}

/// A date in one of the slash, dash or dot orders, with an optional time.
fn dated(text: &str, timezone: &TimeZone) -> Option<ZonedDateTime> {
    static AMERICAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,2})/(\d{1,2})/(\d{4})(?:[ t]+(.+))?$").unwrap());
    static YEAR_FIRST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4})/(\d{1,2})/(\d{1,2})(?:[ t]+(.+))?$").unwrap());
    static DAY_FIRST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,2})[-.](\d{1,2})[-.](\d{4})(?:[ t]+(.+))?$").unwrap());
    let (year, month, day, time) = if let Some(found) = AMERICAN.captures(text) {
        (
            found[3].to_owned(),
            found[1].to_owned(),
            found[2].to_owned(),
            found.get(4),
        )
    } else if let Some(found) = YEAR_FIRST.captures(text) {
        (
            found[1].to_owned(),
            found[2].to_owned(),
            found[3].to_owned(),
            found.get(4),
        )
    } else {
        let found = DAY_FIRST.captures(text)?;
        (
            found[3].to_owned(),
            found[2].to_owned(),
            found[1].to_owned(),
            found.get(4),
        )
    };
    let date = Date::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?).ok()?;
    let time = match time {
        Some(time) => clock(time.as_str())?,
        None => Time::midnight(),
    };
    date.to_datetime(time).to_zoned_datetime(timezone.clone()).ok()
}

/// `H:i`, `H:i:s` or `g:i a`.
fn clock(text: &str) -> Option<Time> {
    static CLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{1,2}):(\d{2})(?::(\d{2}))?\s*(am|pm|a\.m\.|p\.m\.)?$").unwrap());
    let found = CLOCK.captures(text.trim())?;
    let mut hour: i8 = found[1].parse().ok()?;
    let minute: i8 = found[2].parse().ok()?;
    let second: i8 = found.get(3).map_or(Some(0), |second| second.as_str().parse().ok())?;
    if let Some(meridiem) = found.get(4) {
        if !(1..=12).contains(&hour) {
            return None;
        }
        let afternoon = meridiem.as_str().starts_with('p');
        hour = match (hour, afternoon) {
            (12, false) => 0,
            (12, true) => 12,
            (hour, true) => hour + 12,
            (hour, false) => hour,
        };
    }
    Time::new(hour, minute, second, 0).ok()
}

/// The day words and relative offsets, each applied in turn.
fn relative(text: &str, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(?:(today|midnight|tomorrow|yesterday|noon|now)|([+-]?\d+)\s*(seconds|second|secs|sec|minutes|minute|mins|min|hours|hour|days|day|weeks|week|fortnights|fortnight|months|month|years|year)\b(\s+ago)?)",
        )
        .unwrap()
    });
    let mut at = now.clone();
    let mut rest = text;
    let mut matched = false;
    while !rest.trim().is_empty() {
        let found = PART.captures(rest)?;
        rest = &rest[found.get(0)?.end()..];
        matched = true;
        if let Some(word) = found.get(1) {
            let midnight = |at: &ZonedDateTime, days: i64| -> Option<ZonedDateTime> {
                at.date()
                    .checked_add(Span::new().days(days))
                    .ok()?
                    .to_datetime(civil::Time::midnight())
                    .to_zoned_datetime(at.time_zone().clone())
                    .ok()
            };
            at = match word.as_str() {
                "today" | "midnight" => midnight(&at, 0)?,
                "tomorrow" => midnight(&at, 1)?,
                "yesterday" => midnight(&at, -1)?,
                "noon" => at
                    .date()
                    .to_datetime(Time::new(12, 0, 0, 0).ok()?)
                    .to_zoned_datetime(at.time_zone().clone())
                    .ok()?,
                _ => at,
            };
            continue;
        }
        let mut amount: i64 = found[2].trim_start_matches('+').parse().ok()?;
        if found.get(4).is_some() {
            amount = -amount;
        }
        let span = match &found[3] {
            "sec" | "secs" | "second" | "seconds" => Span::new().seconds(amount),
            "min" | "mins" | "minute" | "minutes" => Span::new().minutes(amount),
            "hour" | "hours" => Span::new().hours(amount),
            "day" | "days" => Span::new().days(amount),
            "week" | "weeks" => Span::new().weeks(amount),
            "fortnight" | "fortnights" => Span::new().weeks(amount * 2),
            "month" | "months" => Span::new().months(amount),
            _ => Span::new().years(amount),
        };
        at = at.checked_add(span).ok()?;
    }
    matched.then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Option<String> {
        let timezone = TimeZone::UTC;
        let now = "2026-12-13T10:30:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(timezone.clone());
        parse(text, &now, &timezone).map(|at| at.strftime("%Y-%m-%d %H:%M:%S").to_string())
    }

    #[test]
    fn reads_the_date_orders_php_reads() {
        assert_eq!(at("11/02/2026").as_deref(), Some("2026-11-02 00:00:00"));
        assert_eq!(at("2026/11/02 9:05").as_deref(), Some("2026-11-02 09:05:00"));
        assert_eq!(at("02-11-2026").as_deref(), Some("2026-11-02 00:00:00"));
        assert_eq!(at("02.11.2026 9:05 pm").as_deref(), Some("2026-11-02 21:05:00"));
        assert_eq!(at("13/45/2026"), None);
    }

    #[test]
    fn reads_day_words_and_offsets() {
        assert_eq!(at("tomorrow").as_deref(), Some("2026-12-14 00:00:00"));
        assert_eq!(at("+1 day").as_deref(), Some("2026-12-14 10:30:00"));
        assert_eq!(at("2 hours ago").as_deref(), Some("2026-12-13 08:30:00"));
        assert_eq!(at("tomorrow +2 hours").as_deref(), Some("2026-12-14 02:00:00"));
        assert_eq!(at("@0").as_deref(), Some("1970-01-01 00:00:00"));
        assert_eq!(at("whenever"), None);
    }
}
