use std::cmp::Ordering;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::fmt::strtime::BrokenDownTime;

use super::Field;
use super::decoded::Decoded;
use super::messages::Message;

fn calendar_str(text: &str) -> Option<Date> {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || &bytes[..4] == b"0000"
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

fn instant_str(text: &str) -> Option<Timestamp> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || !bytes[..19]
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
        || &bytes[11..13] >= b"24".as_slice()
        || &bytes[14..16] >= b"60".as_slice()
        || &bytes[17..19] >= b"60".as_slice()
    {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        let start = end;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if !(1..=9).contains(&(end - start)) {
            return None;
        }
    }
    let offset = &bytes[end..];
    match offset {
        [b'Z' | b'z'] => {}
        [b'+' | b'-', h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|byte| byte.is_ascii_digit())
                && &offset[1..3] < b"24".as_slice()
                && &offset[4..6] < b"60".as_slice() => {}
        _ => return None,
    }
    text.parse().ok()
}

fn calendar(value: &Decoded<'_>) -> Option<Date> {
    match value {
        Decoded::Date(date) => Some(*date),
        other => other.as_str().and_then(calendar_str),
    }
}

fn instant(value: &Decoded<'_>) -> Option<Timestamp> {
    match value {
        Decoded::Timestamp(timestamp) => Some(*timestamp),
        other => other.as_str().and_then(instant_str),
    }
}

enum Temporal {
    Calendar(Date),
    Instant(Timestamp),
    /// A date and time without a UTC offset, which only a `date_format` can describe.
    DateTime(DateTime),
    /// A time of day, which only a `date_format` can describe.
    Time(Time),
}

impl Temporal {
    /// Reads text in the first of `formats` it matches, and any other value in the standard formats.
    fn parse(raw: Option<&crate::http::input::InputValue>, value: &Decoded<'_>, formats: &[String]) -> Option<Self> {
        let formatted = value
            .as_str()
            .and_then(|text| formats.iter().find_map(|format| Self::parse_format(format, text)));
        if formatted.is_some() {
            return formatted;
        }
        if let Some(raw) = raw {
            let text = raw.as_str()?;
            return calendar_str(text)
                .map(Self::Calendar)
                .or_else(|| instant_str(text).map(Self::Instant));
        }
        calendar(value)
            .map(Self::Calendar)
            .or_else(|| instant(value).map(Self::Instant))
    }

    fn parse_format(format: &str, text: &str) -> Option<Self> {
        let parsed = formatted(format, text).ok()?;
        let has_offset = parsed.offset().is_some();

        match (parsed.to_date().ok(), parsed.hour()) {
            (Some(_), _) if has_offset => parsed.to_timestamp().ok().map(Self::Instant),
            (Some(date), None) => Some(Self::Calendar(date)),
            // A format can spell the UTC offset as a literal `Z`, so the text may still be a timestamp...
            (Some(date), Some(_)) => match instant_str(text) {
                Some(timestamp) => Some(Self::Instant(timestamp)),
                None => Some(Self::DateTime(date.to_datetime(parsed.to_time().ok()?))),
            },
            // Without a date, times at different offsets have no order...
            (None, _) if has_offset => None,
            (None, _) => parsed.to_time().ok().map(Self::Time),
        }
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Calendar(left), Self::Calendar(right)) => Some(left.cmp(&right)),
            (Self::Instant(left), Self::Instant(right)) => Some(left.cmp(&right)),
            (Self::DateTime(left), Self::DateTime(right)) => Some(left.cmp(&right)),
            (Self::Time(left), Self::Time(right)) => Some(left.cmp(&right)),
            _ => None,
        }
    }
}

fn fixed_precision(format: &str, precision: u8) -> Option<String> {
    let mut fixed = String::with_capacity(format.len() + 2);
    let digit = char::from(b'0' + precision);
    let mut found = false;
    let mut rest = format;
    while let Some(index) = rest.find('%') {
        fixed.push_str(&rest[..index]);
        rest = &rest[index..];
        if let Some(after) = rest.strip_prefix("%f") {
            fixed.extend(['%', digit, 'f']);
            (found, rest) = (true, after);
        } else if let Some(after) = rest.strip_prefix("%.f") {
            fixed.extend(['%', '.', digit, 'f']);
            (found, rest) = (true, after);
        } else {
            // Copy `%` with the next character, so `%%f` stays a literal...
            let length = rest[1..].chars().next().map_or(1, |next| 1 + next.len_utf8());
            fixed.push_str(&rest[..length]);
            rest = &rest[length..];
        }
    }
    fixed.push_str(rest);
    found.then_some(fixed)
}

pub(super) fn formatted(format: &str, text: &str) -> Result<BrokenDownTime, jiff::Error> {
    let parsed = BrokenDownTime::parse(format, text)?;
    let has_date = parsed.year().is_some()
        || parsed.iso_week_year().is_some()
        || parsed.month().is_some()
        || parsed.day().is_some()
        || parsed.day_of_year().is_some()
        || parsed.iso_week().is_some()
        || parsed.weekday().is_some();
    if !has_date && parsed.hour().is_none() {
        return Err(jiff::Error::from_args(format_args!(
            "expected a complete date or a time with an hour"
        )));
    }
    let time = parsed.to_time()?;
    let mut normalized = if has_date {
        BrokenDownTime::from(jiff::civil::DateTime::from_parts(parsed.to_date()?, time))
    } else {
        BrokenDownTime::from(time)
    };
    normalized.set_offset(parsed.offset());
    if has_date && parsed.offset().is_some() {
        parsed.to_timestamp()?;
    }
    // A bare `%f` or `%.f` prints no trailing zeros, so `.120` must also be tried against a fixed precision...
    if normalized.to_string(format)? != text
        && !(1..=9)
            .map_while(|precision| fixed_precision(format, precision))
            .any(|format| normalized.to_string(&format).is_ok_and(|rendered| rendered == text))
    {
        return Err(jiff::Error::from_args(format_args!(
            "input does not match the date format exactly"
        )));
    }
    Ok(parsed)
}

pub(super) fn date(field: &Field<'_>) -> Option<Message> {
    // Check raw string format when submitted so `Date` fields still enforce strict `YYYY-MM-DD`...
    if let Some(raw) = field.value {
        return raw
            .as_str()
            .and_then(calendar_str)
            .is_none()
            .then(|| Message::rule("date"));
    }
    calendar(field.decoded).is_none().then(|| Message::rule("date"))
}

pub(super) fn datetime(field: &Field<'_>) -> Option<Message> {
    if let Some(raw) = field.value {
        return raw
            .as_str()
            .and_then(instant_str)
            .is_none()
            .then(|| Message::rule("datetime"));
    }
    instant(field.decoded).is_none().then(|| Message::rule("datetime"))
}

pub(super) fn timezone(field: &Field<'_>) -> Option<Message> {
    field
        .decoded
        .as_str()
        .and_then(|name| jiff::tz::TimeZone::get(name).ok())
        .is_none()
        .then(|| Message::rule("timezone"))
}

pub(super) fn date_format(field: &Field<'_>, formats: &[String]) -> Option<Message> {
    (!field
        .decoded
        .as_str()
        .is_some_and(|text| formats.iter().any(|format| formatted(format, text).is_ok())))
    .then(|| Message::rule("date_format").with("format", formats.join(", ")))
}

pub(super) fn compare(
    field: &Field<'_>,
    other: &str,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
) -> Option<Message> {
    let formats = field.date_formats();
    let Some(value) = Temporal::parse(field.value, field.decoded, formats) else {
        return Some(Message::rule("date").implied_by_type());
    };
    let order = field
        .other_is_present(other)
        .then(|| {
            let other_formats = field.other_date_formats(other);
            let other_formats = other_formats.as_deref().unwrap_or(formats);
            Temporal::parse(field.get(other), &field.other_decoded(other), other_formats)
        })
        .flatten()
        .and_then(|other| value.compare(other));
    (!order.is_some_and(expected)).then(|| {
        let label = field.other_label(other);
        Message::rule(rule).with("date", label.clone()).with("other", label)
    })
}

/// Compares a value's date, taken in UTC for a timestamp, with today's date in UTC.
pub(super) fn against_today(field: &Field<'_>, rule: &'static str, expected: fn(Ordering) -> bool) -> Option<Message> {
    let date = match Temporal::parse(field.value, field.decoded, field.date_formats()) {
        Some(Temporal::Calendar(date)) => date,
        Some(Temporal::Instant(timestamp)) => jiff::tz::Offset::UTC.to_datetime(timestamp).date(),
        Some(Temporal::DateTime(datetime)) => datetime.date(),
        Some(Temporal::Time(_)) | None => return Some(Message::rule("date").implied_by_type()),
    };

    (!expected(date.cmp(&crate::time::today()))).then(|| Message::rule(rule))
}
