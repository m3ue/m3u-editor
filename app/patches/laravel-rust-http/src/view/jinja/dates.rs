use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Error, ErrorKind};

use crate::time::Dates;

const DEFAULT_FORMAT: &str = "%B %-d, %Y";

/// `{{ post.created_at|date }}`, `{{ post.created_at|date("%b %-d, %H:%M") }}`,
/// `{{ post.created_at|date(tz="America/Chicago") }}`: the date in strftime's
/// format, in UTC unless given another timezone.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn date(value: &Value, format: Option<&str>, kwargs: Kwargs) -> Result<Value, Error> {
    let zone = zone(&kwargs)?;
    kwargs.assert_all_used()?;
    let Some(date) = read(value, "date", &zone)? else {
        return Ok(Value::from(()));
    };

    jiff::fmt::strtime::format(format.unwrap_or(DEFAULT_FORMAT), &date)
        .map(Value::from)
        .map_err(|error| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("`date` can't format the date: {error}"),
            )
        })
}

pub(super) fn for_humans(value: &Value, compact: bool) -> Result<Value, Error> {
    if let Some(date) = value.as_str().and_then(date_only) {
        return Ok(Value::from(if compact {
            date.compact_for_humans()
        } else {
            date.for_humans()
        }));
    }

    let filter = if compact { "compact_for_humans" } else { "for_humans" };
    let Some(then) = read(value, filter, &TimeZone::UTC)? else {
        return Ok(Value::from(()));
    };

    Ok(Value::from(if compact {
        then.compact_for_humans()
    } else {
        then.for_humans()
    }))
}

fn date_only(text: &str) -> Option<Date> {
    // Jiff also reads a date from the start of a date-time, so only the date's own form counts...
    text.parse::<Date>().ok().filter(|date| date.to_string() == text)
}

fn read(value: &Value, filter: &str, zone: &TimeZone) -> Result<Option<ZonedDateTime>, Error> {
    if value.is_none() || value.is_undefined() {
        return Ok(None);
    }

    if value.kind() == ValueKind::Number {
        return i64::try_from(value.clone())
            .ok()
            .and_then(|seconds| Timestamp::from_second(seconds).ok())
            .map(|timestamp| Some(timestamp.to_zoned_datetime(zone.clone())))
            .ok_or_else(|| unreadable(filter, &value.to_string()));
    }

    let Some(text) = value.as_str() else {
        return Err(unreadable(filter, &value.to_string()));
    };
    if let Ok(timestamp) = text.parse::<Timestamp>() {
        return Ok(Some(timestamp.to_zoned_datetime(zone.clone())));
    }
    if let Ok(zoned) = text.parse::<ZonedDateTime>() {
        return Ok(Some(zoned.with_time_zone(zone.clone())));
    }
    if let Ok(datetime) = text.parse::<DateTime>() {
        return datetime
            .to_zoned_datetime(zone.clone())
            .map(Some)
            .map_err(|_| unreadable(filter, text));
    }
    if let Ok(date) = text.parse::<Date>() {
        return date
            .to_zoned_datetime(zone.clone())
            .map(Some)
            .map_err(|_| unreadable(filter, text));
    }

    Err(unreadable(filter, text))
}

fn unreadable(filter: &str, value: &str) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!(
            "`{filter}` can't read `{value}` as a date: give it a timestamp such as `2026-10-05T14:30:00Z`, \
             a date such as `2026-10-05`, or a Unix timestamp"
        ),
    )
}

fn zone(kwargs: &Kwargs) -> Result<TimeZone, Error> {
    kwargs.get::<Option<&str>>("tz")?.map_or_else(
        || Ok(TimeZone::UTC),
        |name| {
            TimeZone::get(name).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("`{name}` isn't a timezone, such as `UTC` or `America/Chicago`"),
                )
            })
        },
    )
}
