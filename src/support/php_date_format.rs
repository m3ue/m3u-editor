//! PHP's `DateTime::createFromFormat()` (as `Carbon::createFromFormat()` calls it) for the
//! formats AED profiles read channel titles with: the parse rules of timelib's
//! `timelib_parse_from_format()`, including its overflow (`25:10` is the next day's 01:10)
//! and how fields the format doesn't name come from the current time.
//!
//! Timezone abbreviations are the common US and European ones; PHP knows many more.

use laravel::time::civil::{self, Date, DateTime};
use laravel::time::tz::{Offset, TimeZone};
use laravel::time::{Span, Timestamp, ZonedDateTime};

/// The fields the text named (`TIMELIB_UNSET` is `None`).
#[derive(Default)]
struct Fields {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
    second: Option<i64>,
    microsecond: Option<i64>,
    /// `D`/`l`: the weekday the date moves forward to (0 is Sunday).
    weekday: Option<i64>,
    timezone: Option<TimeZone>,
    unix: Option<i64>,
}

impl Fields {
    /// `!`: every field back to the Unix epoch.
    fn reset(&mut self) {
        *self = Fields {
            year: Some(1970),
            month: Some(1),
            day: Some(1),
            hour: Some(0),
            minute: Some(0),
            second: Some(0),
            microsecond: Some(0),
            ..Fields::default()
        };
    }

    /// `|`: the fields not yet named back to the Unix epoch.
    fn reset_unset(&mut self) {
        self.year.get_or_insert(1970);
        self.month.get_or_insert(1);
        self.day.get_or_insert(1);
        self.hour.get_or_insert(0);
        self.minute.get_or_insert(0);
        self.second.get_or_insert(0);
        self.microsecond.get_or_insert(0);
    }
}

/// `DateTime::createFromFormat($format, $text, new DateTimeZone($timezone))` at `now`, or
/// `None` when PHP reports an error (Carbon throws `InvalidFormatException`).
pub fn create_from_format(format: &str, text: &str, timezone: &TimeZone, now: Timestamp) -> Option<ZonedDateTime> {
    let fields = parse(format.as_bytes(), text.as_bytes())?;
    if let Some(unix) = fields.unix {
        let mut at = Timestamp::from_second(unix).ok()?;
        if let Some(microsecond) = fields.microsecond {
            at = at.checked_add(Span::new().microseconds(microsecond)).ok()?;
        }
        return Some(at.to_zoned_datetime(fields.timezone.unwrap_or(TimeZone::UTC)));
    }

    let zone = fields.timezone.clone().unwrap_or_else(|| timezone.clone());
    let current = now.to_zoned_datetime(zone.clone());
    let any_time =
        fields.hour.is_some() || fields.minute.is_some() || fields.second.is_some() || fields.microsecond.is_some();
    let (hour, minute, second, microsecond) = if any_time {
        (
            fields.hour.unwrap_or(0),
            fields.minute.unwrap_or(0),
            fields.second.unwrap_or(0),
            fields.microsecond.unwrap_or(0),
        )
    } else {
        (
            i64::from(current.hour()),
            i64::from(current.minute()),
            i64::from(current.second()),
            0,
        )
    };
    let year = fields.year.unwrap_or(i64::from(current.year()));
    let month = fields.month.unwrap_or(i64::from(current.month()));
    let day = fields.day.unwrap_or(i64::from(current.day()));

    // timelib's range normalization: months, then days, then the time roll over
    let year = i16::try_from(year).ok()?;
    let mut local = Date::new(year, 1, 1)
        .ok()?
        .checked_add(Span::new().months(month - 1))
        .ok()?
        .checked_add(Span::new().days(day - 1))
        .ok()?
        .to_datetime(civil::Time::midnight())
        .checked_add(
            Span::new()
                .hours(hour)
                .minutes(minute)
                .seconds(second)
                .microseconds(microsecond),
        )
        .ok()?;

    // "this <weekday>": the same day when it already is one, else the next
    if let Some(weekday) = fields.weekday {
        let current = i64::from(local.date().weekday().to_sunday_zero_offset());
        local = local
            .checked_add(Span::new().days((weekday - current).rem_euclid(7)))
            .ok()?;
    }
    zoned(local, zone)
}

fn zoned(local: DateTime, zone: TimeZone) -> Option<ZonedDateTime> {
    local.to_zoned_datetime(zone).ok()
}

/// timelib's format loop: the named fields, or `None` on an error.
fn parse(format: &[u8], text: &[u8]) -> Option<Fields> {
    let mut fields = Fields::default();
    let mut at = 0;
    let mut position = 0;
    let mut allow_extra = false;

    while position < format.len() && at < text.len() {
        let character = format[position];
        match character {
            b'd' | b'j' => fields.day = Some(number(text, &mut at, 2)?.0),
            b'S' => {
                let suffix = text.get(at..at + 2).map(|suffix| suffix.to_ascii_lowercase());
                if matches!(suffix.as_deref(), Some(b"st" | b"nd" | b"rd" | b"th")) {
                    at += 2;
                }
            }
            b'z' => {
                let (day_of_year, _) = number(text, &mut at, 3)?;
                fields.year?;
                fields.month = Some(1);
                fields.day = Some(day_of_year + 1);
            }
            b'm' | b'n' => fields.month = Some(number(text, &mut at, 2)?.0),
            b'M' | b'F' => fields.month = Some(month_name(text, &mut at)?),
            b'D' | b'l' => fields.weekday = Some(weekday_name(text, &mut at)?),
            b'y' => {
                let (year, length) = number(text, &mut at, 2)?;
                if length < 2 {
                    return None;
                }
                fields.year = Some(if year < 70 { year + 2000 } else { year + 1900 });
            }
            b'Y' => fields.year = Some(number(text, &mut at, 4)?.0),
            b'a' | b'A' => {
                let hour = fields.hour?;
                fields.hour = Some(hour + meridian(text, &mut at, hour)?);
            }
            b'g' | b'h' => {
                let (hour, _) = number(text, &mut at, 2)?;
                if hour > 12 {
                    return None;
                }
                fields.hour = Some(hour);
            }
            b'G' | b'H' => fields.hour = Some(number(text, &mut at, 2)?.0),
            b'i' => {
                let (minute, length) = number(text, &mut at, 2)?;
                if length != 2 {
                    return None;
                }
                fields.minute = Some(minute);
            }
            b's' => {
                let (second, length) = number(text, &mut at, 2)?;
                if length != 2 {
                    return None;
                }
                fields.second = Some(second);
            }
            b'v' => {
                let (millisecond, length) = number(text, &mut at, 3)?;
                if length != 3 {
                    return None;
                }
                fields.microsecond = Some(millisecond * 1000);
            }
            b'u' => {
                let (fraction, length) = number(text, &mut at, 6)?;
                fields.microsecond = Some(fraction * 10_i64.pow(6 - length as u32));
            }
            b' ' => {
                while at < text.len() && matches!(text[at], b' ' | b'\t') {
                    at += 1;
                }
            }
            b'U' => {
                let negative = text[at] == b'-';
                if matches!(text[at], b'-' | b'+') {
                    at += 1;
                }
                let (seconds, _) = number(text, &mut at, 19)?;
                fields.unix = Some(if negative { -seconds } else { seconds });
                fields.timezone = Some(TimeZone::UTC);
            }
            b'e' | b'T' | b'O' | b'P' | b'p' => fields.timezone = Some(timezone(text, &mut at)?),
            b'#' => {
                if !b";:/.,-()".contains(&text[at]) {
                    return None;
                }
                at += 1;
            }
            b';' | b':' | b'/' | b'.' | b',' | b'-' | b'(' | b')' => {
                if text[at] != character {
                    return None;
                }
                at += 1;
            }
            b'!' => fields.reset(),
            b'|' => fields.reset_unset(),
            b'?' => at += 1,
            b'*' => {
                at += 1;
                while at < text.len() && !b" \t.,:;/-0123456789".contains(&text[at]) {
                    at += 1;
                }
            }
            b'+' => allow_extra = true,
            b'\\' => {
                position += 1;
                if format.get(position) != Some(&text[at]) {
                    return None;
                }
                at += 1;
            }
            literal => {
                if text[at] != literal {
                    return None;
                }
                at += 1;
            }
        }
        position += 1;
    }

    if at < text.len() && !allow_extra {
        return None;
    }
    // Only reset specifiers may outlast the text
    while position < format.len() {
        match format[position] {
            b'!' => fields.reset(),
            b'|' => fields.reset_unset(),
            b'+' => {}
            _ => return None,
        }
        position += 1;
    }
    Some(fields)
}

/// `TIMELIB_CHECK_NUMBER` then `timelib_get_nr_ex()`: up to `max` digits, which must start
/// right here. The value and how many digits it had.
fn number(text: &[u8], at: &mut usize, max: usize) -> Option<(i64, usize)> {
    let start = *at;
    while *at < text.len() && *at - start < max && text[*at].is_ascii_digit() {
        *at += 1;
    }
    if *at == start {
        return None;
    }
    let digits = std::str::from_utf8(&text[start..*at]).ok()?;
    Some((digits.parse().ok()?, *at - start))
}

fn word<'a>(text: &'a [u8], at: &mut usize) -> &'a [u8] {
    let start = *at;
    while *at < text.len() && text[*at].is_ascii_alphabetic() {
        *at += 1;
    }
    &text[start..*at]
}

/// `timelib_lookup_month()`: English names, abbreviations (and `sept`) and Roman numerals.
fn month_name(text: &[u8], at: &mut usize) -> Option<i64> {
    const MONTHS: [(&str, &str, &str); 12] = [
        ("january", "jan", "i"),
        ("february", "feb", "ii"),
        ("march", "mar", "iii"),
        ("april", "apr", "iv"),
        ("may", "may", "v"),
        ("june", "jun", "vi"),
        ("july", "jul", "vii"),
        ("august", "aug", "viii"),
        ("september", "sep", "ix"),
        ("october", "oct", "x"),
        ("november", "nov", "xi"),
        ("december", "dec", "xii"),
    ];
    let name = String::from_utf8_lossy(word(text, at)).to_ascii_lowercase();
    if name == "sept" {
        return Some(9);
    }
    MONTHS
        .iter()
        .position(|(full, short, roman)| name == *full || name == *short || name == *roman)
        .map(|index| index as i64 + 1)
}

/// `timelib_lookup_relunit()` for a weekday: its English name or abbreviation.
fn weekday_name(text: &[u8], at: &mut usize) -> Option<i64> {
    const DAYS: [&str; 7] = [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ];
    let name = String::from_utf8_lossy(word(text, at)).to_ascii_lowercase();
    DAYS.iter()
        .position(|day| name == *day || name == day[..3])
        .map(|index| index as i64)
}

/// `timelib_meridian_with_check()`: `am`, `pm`, `a.m.` or `p.m.` in any case, as the hours
/// to add.
fn meridian(text: &[u8], at: &mut usize, hour: i64) -> Option<i64> {
    let rest = text[*at..].to_ascii_lowercase();
    let (is_pm, length) = if rest.starts_with(b"a.m.") {
        (false, 4)
    } else if rest.starts_with(b"p.m.") {
        (true, 4)
    } else if rest.starts_with(b"am") {
        (false, 2)
    } else if rest.starts_with(b"pm") {
        (true, 2)
    } else {
        return None;
    };
    *at += length;
    Some(match (is_pm, hour) {
        (false, 12) => -12,
        (true, 12) | (false, _) => 0,
        (true, _) => 12,
    })
}

/// `timelib_parse_zone()`: an offset, `Z`, an abbreviation or an identifier.
fn timezone(text: &[u8], at: &mut usize) -> Option<TimeZone> {
    if matches!(text[*at], b'+' | b'-') {
        let negative = text[*at] == b'-';
        *at += 1;
        let (hours, minutes) = {
            let (first, length) = number(text, at, 4)?;
            if length > 2 {
                (first / 100, first % 100)
            } else if text.get(*at) == Some(&b':') {
                *at += 1;
                (first, number(text, at, 2)?.0)
            } else {
                (first, 0)
            }
        };
        let seconds = (hours * 3600 + minutes * 60) as i32;
        return Some(TimeZone::fixed(
            Offset::from_seconds(if negative { -seconds } else { seconds }).ok()?,
        ));
    }

    let start = *at;
    while *at < text.len() && (text[*at].is_ascii_alphanumeric() || matches!(text[*at], b'/' | b'_' | b'-' | b'+')) {
        *at += 1;
    }
    let name = std::str::from_utf8(&text[start..*at]).ok()?;
    let hours = match name.to_ascii_uppercase().as_str() {
        "Z" | "UTC" | "GMT" | "WET" => Some(0),
        "BST" | "CET" | "WEST" => Some(1),
        "CEST" | "EET" => Some(2),
        "EEST" => Some(3),
        "EST" => Some(-5),
        "EDT" => Some(-4),
        "CST" => Some(-6),
        "CDT" => Some(-5),
        "MST" => Some(-7),
        "MDT" => Some(-6),
        "PST" => Some(-8),
        "PDT" => Some(-7),
        _ => None,
    };
    match hours {
        Some(0) if name.eq_ignore_ascii_case("UTC") || name.eq_ignore_ascii_case("Z") => Some(TimeZone::UTC),
        Some(hours) => Some(TimeZone::fixed(Offset::from_hours(hours).ok()?)),
        None => TimeZone::get(name).ok(),
    }
}

/// PHP's `date()` (`DateTime::format()`, as `Carbon::format()` calls it): `at` written with a
/// PHP format string, such as the `date_format` setting.
pub fn format(at: &ZonedDateTime, format: &str) -> String {
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(char) = chars.next() {
        let hour12 = match at.hour() % 12 {
            0 => 12,
            hour => hour,
        };
        match char {
            'd' => out.push_str(&format!("{:02}", at.day())),
            'D' => out.push_str(&at.strftime("%a").to_string()),
            'j' => out.push_str(&at.day().to_string()),
            'l' => out.push_str(&at.strftime("%A").to_string()),
            'N' => out.push_str(&at.weekday().to_monday_one_offset().to_string()),
            'S' => out.push_str(match at.day() {
                1 | 21 | 31 => "st",
                2 | 22 => "nd",
                3 | 23 => "rd",
                _ => "th",
            }),
            'w' => out.push_str(&at.weekday().to_sunday_zero_offset().to_string()),
            'z' => out.push_str(&(at.day_of_year() - 1).to_string()),
            'W' => out.push_str(&format!("{:02}", at.date().iso_week_date().week())),
            'F' => out.push_str(&at.strftime("%B").to_string()),
            'M' => out.push_str(&at.strftime("%b").to_string()),
            'm' => out.push_str(&format!("{:02}", at.month())),
            'n' => out.push_str(&at.month().to_string()),
            't' => out.push_str(&at.days_in_month().to_string()),
            'L' => out.push(if at.in_leap_year() { '1' } else { '0' }),
            'o' => out.push_str(&at.date().iso_week_date().year().to_string()),
            'Y' => out.push_str(&at.year().to_string()),
            'y' => out.push_str(&format!("{:02}", at.year().rem_euclid(100))),
            'a' => out.push_str(if at.hour() < 12 { "am" } else { "pm" }),
            'A' => out.push_str(if at.hour() < 12 { "AM" } else { "PM" }),
            'g' => out.push_str(&hour12.to_string()),
            'G' => out.push_str(&at.hour().to_string()),
            'h' => out.push_str(&format!("{hour12:02}")),
            'H' => out.push_str(&format!("{:02}", at.hour())),
            'i' => out.push_str(&format!("{:02}", at.minute())),
            's' => out.push_str(&format!("{:02}", at.second())),
            'u' => out.push_str(&format!("{:06}", at.subsec_nanosecond() / 1_000)),
            'v' => out.push_str(&format!("{:03}", at.subsec_nanosecond() / 1_000_000)),
            'e' => out.push_str(at.time_zone().iana_name().unwrap_or("UTC")),
            'T' => out.push_str(&at.strftime("%Z").to_string()),
            'P' => out.push_str(&at.strftime("%:z").to_string()),
            'p' if at.offset().seconds() == 0 => out.push('Z'),
            'p' => out.push_str(&at.strftime("%:z").to_string()),
            'O' => out.push_str(&at.strftime("%z").to_string()),
            'Z' => out.push_str(&at.offset().seconds().to_string()),
            'c' => out.push_str(&self::format(at, "Y-m-d\\TH:i:sP")),
            'r' => out.push_str(&self::format(at, "D, d M Y H:i:s O")),
            'U' => out.push_str(&at.timestamp().as_second().to_string()),
            '\\' => out.extend(chars.next()),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outputs of PHP 8.4's `DateTime::createFromFormat($format, $text, new
    /// DateTimeZone('America/New_York'))` at 2026-12-04 17:57:36 there.
    #[test]
    fn formats_like_php_date() {
        let at: Timestamp = "2026-03-01T17:05:09.123456Z".parse().unwrap();
        let at = at.to_zoned_datetime(TimeZone::get("America/New_York").unwrap());
        assert_eq!(format(&at, "Y-m-d H:i:s"), "2026-03-01 12:05:09");
        assert_eq!(format(&at, "D, M jS Y g:i A T"), "Sun, Mar 1st 2026 12:05 PM EST");
        assert_eq!(
            format(&at, "l \\a\\t G \\o\\f N w z t L u v O P"),
            "Sunday at 12 of 7 0 59 31 0 123456 123 -0500 -05:00"
        );
        assert_eq!(format(&at, "c"), "2026-03-01T12:05:09-05:00");
        assert_eq!(format(&at, "U"), "1772384709");
    }

    #[test]
    fn parses_like_php() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let now: Timestamp = "2026-12-04T22:57:36Z".parse().unwrap();
        let parse = |format: &str, text: &str| {
            create_from_format(format, text, &zone, now)
                .map(|zoned| zoned.strftime("%Y-%m-%d %H:%M:%S.%6f").to_string())
        };
        let cases: [(&str, &str, Option<&str>); 33] = [
            ("Y", "26", Some("0026-12-04 17:57:36.000000")),
            ("Y", "20261", None),
            ("H:i", "25:10", Some("2026-12-05 01:10:00.000000")),
            ("g:i A", "13:10 PM", None),
            ("g:i A", "12:10 AM", Some("2026-12-04 00:10:00.000000")),
            ("g:i A", "12:10 a.m.", Some("2026-12-04 00:10:00.000000")),
            ("g:i a", "9:05 P.M.", Some("2026-12-04 21:05:00.000000")),
            ("D H:i", "Fri 20:30", Some("2026-12-04 20:30:00.000000")),
            ("l H:i", "Friday 20:30", Some("2026-12-04 20:30:00.000000")),
            ("D H:i", "Thurs 20:30", None),
            ("j", "  5", None),
            ("H:i", "9:5", None),
            ("H:i", "20:30 ", None),
            ("H:i ", "20:30", None),
            ("d M", "05 sept", Some("2026-09-05 17:57:36.000000")),
            ("d M", "05 IX", Some("2026-09-05 17:57:36.000000")),
            ("dS M", "5th Dec", Some("2026-12-05 17:57:36.000000")),
            ("H#i", "20,30", Some("2026-12-04 20:30:00.000000")),
            ("Hi", "2030", Some("2026-12-04 20:30:00.000000")),
            ("G\\h i", "20h 30", Some("2026-12-04 20:30:00.000000")),
            ("H:i", "20:30PM", None),
            ("n/j g:i A", "12/31 8:00 PM", Some("2026-12-31 20:00:00.000000")),
            ("m/d", "13/01", Some("2027-01-01 17:57:36.000000")),
            ("d.m.y H:i", "05.12.26 20:30", Some("2026-12-05 20:30:00.000000")),
            ("Y-m-d", "2026-02-30", Some("2026-03-02 17:57:36.000000")),
            ("d/m", "00/01", Some("2025-12-31 17:57:36.000000")),
            ("*:i", "xx:30", Some("2026-12-04 00:30:00.000000")),
            ("?H:i", "x20:30", Some("2026-12-04 20:30:00.000000")),
            ("H:i+", "20:30 extra", Some("2026-12-04 20:30:00.000000")),
            ("!H:i", "20:30", Some("1970-01-01 20:30:00.000000")),
            ("d/m|", "05/01", Some("1970-01-05 00:00:00.000000")),
            ("u", "5", Some("2026-12-04 00:00:00.500000")),
            ("H:i:s.v", "20:30:15.123", Some("2026-12-04 20:30:15.123000")),
        ];
        for (format, text, expected) in cases {
            assert_eq!(parse(format, text).as_deref(), expected, "{format} {text}");
        }

        let offset = |format: &str, text: &str| {
            create_from_format(format, text, &zone, now).map(|zoned| zoned.strftime("%H:%M %:z").to_string())
        };
        assert_eq!(offset("H:i T", "20:30 EST").as_deref(), Some("20:30 -05:00"));
        assert_eq!(offset("H:i P", "20:30 +05:30").as_deref(), Some("20:30 +05:30"));
        assert_eq!(offset("H:i O", "20:30 -0500").as_deref(), Some("20:30 -05:00"));
        assert_eq!(offset("H:i e", "20:30 Europe/London").as_deref(), Some("20:30 +00:00"));
    }
}
