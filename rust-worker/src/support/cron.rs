//! Cron expressions, as `dragonmantank/cron-expression` reads them for sync schedules.

use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ZonedDateTime};

/// When an expression next runs after now, in `timezone`.
#[derive(Clone, Debug, PartialEq)]
pub enum NextRun {
    /// Not a cron expression (`CronExpression::isValidExpression()` fails).
    Invalid,
    /// Valid, but no date ever matches it (February 31st).
    Never,
    At(ZonedDateTime),
}

/// `(new CronExpression($expression))->getNextRunDate(now())`.
pub fn next_run(expression: &str, timezone: &TimeZone) -> NextRun {
    next_run_after(expression, timezone, crate::support::app_time::instant())
}

/// [`next_run`] after `from`.
fn next_run_after(expression: &str, timezone: &TimeZone, from: Timestamp) -> NextRun {
    let zone = timezone.iana_name().unwrap_or("UTC");
    let Ok(crontab) = cronexpr::parse_crontab(&format!("{} {zone}", expression.trim())) else {
        return NextRun::Invalid;
    };
    let from = from.to_string();
    let Ok(next) = crontab.find_next(from.as_str()) else {
        return NextRun::Never;
    };
    match Timestamp::from_second(next.timestamp().as_second()) {
        Ok(at) => NextRun::At(at.to_zoned_datetime(timezone.clone())),
        Err(_) => NextRun::Never,
    }
}

/// `Playlist::nextSyncForInterval()`: the interval's next run ("24hr" is midnight), or
/// `None` when it's empty or not a valid expression.
pub fn next_sync(interval: &str, timezone: &TimeZone) -> Option<ZonedDateTime> {
    next_sync_after(interval, timezone, crate::support::app_time::instant())
}

fn next_sync_after(interval: &str, timezone: &TimeZone, from: Timestamp) -> Option<ZonedDateTime> {
    let expression = match interval.trim() {
        "24hr" => "0 0 * * *",
        "" => return None,
        expression => expression,
    };
    match next_run_after(expression, timezone, from) {
        NextRun::At(at) => Some(at),
        NextRun::Invalid | NextRun::Never => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_invalid_from_never() {
        let utc = TimeZone::UTC;
        let from: Timestamp = "2026-12-10T12:00:00Z".parse().unwrap();
        let at = |expression| next_run_after(expression, &utc, from);
        assert_eq!(
            at("0 3 * * *"),
            NextRun::At(
                "2026-12-11T03:00:00Z"
                    .parse::<Timestamp>()
                    .unwrap()
                    .to_zoned_datetime(utc.clone())
            )
        );
        assert_eq!(at("not a cron"), NextRun::Invalid);
        assert_eq!(at("0 0 31 2 *"), NextRun::Never);
        assert!(next_sync_after("24hr", &utc, from).is_some());
        assert!(next_sync_after("", &utc, from).is_none());
    }
}
