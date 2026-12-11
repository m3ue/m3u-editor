//! Cron expressions, as `dragonmantank/cron-expression` reads them for sync schedules, and
//! `CronService`'s descriptions, presets and upcoming runs for the cron helper.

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

pub fn next_sync_after(interval: &str, timezone: &TimeZone, from: Timestamp) -> Option<ZonedDateTime> {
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

/// `(new CronExpression($expression))->isDue()` at `at`: the expression runs in `at`'s minute.
/// An invalid expression is never due.
pub fn is_due(expression: &str, timezone: &TimeZone, at: Timestamp) -> bool {
    let minute = Timestamp::from_second(at.as_second() - at.as_second().rem_euclid(60)).unwrap_or(at);
    let before = Timestamp::from_second(minute.as_second() - 1).unwrap_or(minute);
    match next_run_after(expression, timezone, before) {
        NextRun::At(next) => next.timestamp() == minute,
        NextRun::Invalid | NextRun::Never => false,
    }
}

/// `CronService::presets()`: an expression and what it means.
pub const PRESETS: [(&str, &str); 15] = [
    ("* * * * *", "Every minute"),
    ("*/5 * * * *", "Every 5 minutes"),
    ("*/15 * * * *", "Every 15 minutes"),
    ("*/30 * * * *", "Every 30 minutes"),
    ("0 * * * *", "Every hour"),
    ("0 */2 * * *", "Every 2 hours"),
    ("0 */4 * * *", "Every 4 hours"),
    ("0 */6 * * *", "Every 6 hours"),
    ("0 */12 * * *", "Every 12 hours"),
    ("0 0 * * *", "Daily at midnight"),
    ("0 3 * * *", "Daily at 3:00"),
    ("0 6 * * *", "Daily at 6:00"),
    ("0 0 * * 1", "Weekly (Monday midnight)"),
    ("0 0 * * 0", "Weekly (Sunday midnight)"),
    ("0 0 1 * *", "Monthly (1st at midnight)"),
];

/// `CronService::nextRuns()`: the next `count` runs after now.
pub fn next_runs(expression: &str, timezone: &TimeZone, count: usize) -> Vec<ZonedDateTime> {
    next_runs_after(expression, timezone, count, crate::support::app_time::instant())
}

fn next_runs_after(expression: &str, timezone: &TimeZone, count: usize, from: Timestamp) -> Vec<ZonedDateTime> {
    let zone = timezone.iana_name().unwrap_or("UTC");
    let Ok(crontab) = cronexpr::parse_crontab(&format!("{} {zone}", expression.trim())) else {
        return Vec::new();
    };
    let Ok(runs) = crontab.iter_after(from.to_string().as_str()) else {
        return Vec::new();
    };
    runs.take(count)
        .map_while(Result::ok)
        .filter_map(|run| Timestamp::from_second(run.timestamp().as_second()).ok())
        .map(|at| at.to_zoned_datetime(timezone.clone()))
        .collect()
}

/// `CronService::describe()`: common patterns in words, else the expression itself.
pub fn describe(expression: &str) -> String {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    let [minute, hour, dom, month, dow] = parts[..] else {
        return expression.to_owned();
    };
    let numeric = |part: &str| part.parse::<f64>().is_ok();
    let time = |hour: &str, minute: &str| format!("{hour:0>2}:{minute:0>2}");
    let every_day = dom == "*" && month == "*" && dow == "*";

    if minute == "*" && hour == "*" && every_day {
        "Every minute".to_owned()
    } else if let Some(minutes) = step(minute).filter(|_| hour == "*" && every_day) {
        format!("Every {minutes} minutes")
    } else if minute == "0" && hour == "*" && every_day {
        "Hourly".to_owned()
    } else if numeric(minute) && hour == "*" && every_day {
        format!("Every hour at minute {minute}")
    } else if let Some(hours) = step(hour).filter(|_| numeric(minute) && every_day) {
        let at = if minute == "0" {
            String::new()
        } else {
            format!(" at minute {minute}")
        };
        format!("Every {hours} hours{at}")
    } else if numeric(minute) && numeric(hour) && dom == "*" && month == "*" && numeric(dow) {
        format!("Weekly on {} at {}", day_name(dow), time(hour, minute))
    } else if numeric(minute) && numeric(hour) && numeric(dom) && month == "*" && dow == "*" {
        format!("Monthly on day {dom} at {}", time(hour, minute))
    } else if numeric(minute) && numeric(hour) && numeric(dom) && numeric(month) && dow == "*" {
        format!("Yearly on {} {dom} at {}", month_name(month), time(hour, minute))
    } else if numeric(minute) && numeric(hour) && every_day {
        format!("Daily at {}", time(hour, minute))
    } else {
        expression.to_owned()
    }
}

/// The `n` of `*/n`.
fn step(part: &str) -> Option<&str> {
    part.strip_prefix("*/")
        .filter(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `(int)` a numeric part, as PHP truncates it.
fn int(part: &str) -> i64 {
    part.parse::<f64>().map_or(0, |value| value as i64)
}

fn day_name(day: &str) -> String {
    let names = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let day = int(day);
    usize::try_from(day)
        .ok()
        .and_then(|index| names.get(index))
        .map_or_else(|| format!("day {day}"), |name| (*name).to_owned())
}

fn month_name(month: &str) -> String {
    let names = [
        "",
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let month = int(month);
    usize::try_from(month)
        .ok()
        .and_then(|index| names.get(index))
        .map_or_else(|| format!("month {month}"), |name| (*name).to_owned())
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

    #[test]
    fn is_due_within_its_minute_in_the_timezone() {
        let new_york = TimeZone::get("America/New_York").unwrap();
        // 03:00:42 in New York
        let at: Timestamp = "2026-12-10T08:00:42Z".parse().unwrap();
        assert!(is_due("0 3 * * *", &new_york, at));
        assert!(!is_due("0 3 * * *", &TimeZone::UTC, at));
        assert!(is_due("* * * * *", &TimeZone::UTC, at));
        assert!(!is_due("1 3 * * *", &new_york, at));
        assert!(!is_due("", &new_york, at));
    }

    #[test]
    fn lists_the_next_runs() {
        let utc = TimeZone::UTC;
        let from: Timestamp = "2026-12-10T12:00:00Z".parse().unwrap();
        let runs: Vec<String> = next_runs_after("0 */6 * * *", &utc, 3, from)
            .iter()
            .map(|at| crate::support::php_date_format::format(at, r"D, M j Y \a\t H:i"))
            .collect();
        assert_eq!(
            runs,
            [
                "Thu, Dec 10 2026 at 18:00",
                "Fri, Dec 11 2026 at 00:00",
                "Fri, Dec 11 2026 at 06:00"
            ]
        );
        assert!(next_runs_after("nope", &utc, 3, from).is_empty());
    }

    #[test]
    fn describes_as_the_cron_service_does() {
        for (expression, description) in [
            ("* * * * *", "Every minute"),
            ("*/5 * * * *", "Every 5 minutes"),
            ("0 * * * *", "Hourly"),
            ("15 * * * *", "Every hour at minute 15"),
            ("0 */6 * * *", "Every 6 hours"),
            ("30 */2 * * *", "Every 2 hours at minute 30"),
            ("0 3 * * 1", "Weekly on Monday at 03:00"),
            ("0 0 1 * *", "Monthly on day 1 at 00:00"),
            ("5 4 25 12 *", "Yearly on December 25 at 04:05"),
            ("0 3 * * *", "Daily at 03:00"),
            ("0 3 * * 1-5", "0 3 * * 1-5"),
            ("0 0 * * 7", "Weekly on day 7 at 00:00"),
        ] {
            assert_eq!(describe(expression), description, "{expression}");
        }
    }
}
