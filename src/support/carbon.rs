//! The Carbon calls the proxy pages make: `Carbon::parse($text, 'UTC')` of the m3u-proxy's ISO
//! timestamps, `diffInSeconds()` and `diffForHumans(null, true)` in English.

use laravel::time::civil::{self, DateTime};
use laravel::time::tz::{Offset, TimeZone};
use laravel::time::{Timestamp, ZonedDateTime};

/// `Carbon::parse($text, 'UTC')` of an ISO 8601 date and time (Python's `isoformat()`): a
/// `T` or space between them, optional fractional seconds, and a `Z` or `±HH:MM` offset kept
/// as the instant's zone (UTC without one). Other text is `None`.
pub fn parse_iso(text: &str) -> Option<ZonedDateTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || !text.is_char_boundary(19)
        || !matches!(bytes[10], b'T' | b' ')
        || !bytes[..10].iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    {
        return None;
    }
    let (local, offset) = match text.strip_suffix('Z') {
        Some(local) => (local, Some(Offset::UTC)),
        None => match text[19..].find(['+', '-']) {
            Some(at) => {
                let (local, offset) = text.split_at(19 + at);
                (local, Some(offset_of(offset)?))
            }
            None => (text, None),
        },
    };
    let rest = &local[19..];
    if !(rest.is_empty()
        || rest.len() > 1 && rest.starts_with('.') && rest[1..].bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let local: DateTime = local.replacen(' ', "T", 1).parse().ok()?;
    let zone = offset.map_or(TimeZone::UTC, TimeZone::fixed);
    local.to_zoned_datetime(zone).ok()
}

/// A `±HH:MM` (or `±HHMM`) offset.
fn offset_of(text: &str) -> Option<Offset> {
    let sign = if text.starts_with('-') { -1 } else { 1 };
    let digits = text[1..].replace(':', "");
    if digits.len() != 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    Offset::from_seconds(sign * (hours * 3600 + minutes * 60)).ok()
}

/// `$date->locale($locale)->isoFormat('llll')` for the locales the editor ships (`en`, `de`,
/// `es`, `fr`, `zh_CN`); any other locale reads as English, as Carbon's fallback does.
pub fn iso_llll(at: &ZonedDateTime, locale: &str) -> String {
    const DAYS: [[&str; 7]; 5] = [
        ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
        ["So.", "Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa."],
        ["dom.", "lun.", "mar.", "mié.", "jue.", "vie.", "sáb."],
        ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
        ["周日", "周一", "周二", "周三", "周四", "周五", "周六"],
    ];
    const MONTHS: [[&str; 12]; 4] = [
        [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ],
        [
            "Jan", "Feb", "Mär", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez",
        ],
        [
            "ene.", "feb.", "mar.", "abr.", "may.", "jun.", "jul.", "ago.", "sep.", "oct.", "nov.", "dic.",
        ],
        [
            "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc.",
        ],
    ];
    let language = match locale.split(['_', '-']).next().unwrap_or("en") {
        "de" => 1,
        "es" => 2,
        "fr" => 3,
        "zh" => 4,
        _ => 0,
    };
    let (year, month, day) = (at.year(), at.month() as usize, at.day());
    let (hour, minute) = (at.hour(), at.minute());
    let weekday = DAYS[language][at.weekday().to_sunday_zero_offset() as usize];
    let twelve = if hour % 12 == 0 { 12 } else { hour % 12 };
    match language {
        1 => format!(
            "{weekday}, {day}. {} {year} {hour:02}:{minute:02}",
            MONTHS[1][month - 1]
        ),
        2 => format!(
            "{weekday}, {day} de {} de {year} {hour}:{minute:02}",
            MONTHS[2][month - 1]
        ),
        3 => format!("{weekday} {day} {} {year} {hour:02}:{minute:02}", MONTHS[3][month - 1]),
        4 => {
            // Carbon's zh meridiem, by the time as hhmm
            let meridiem = match i32::from(hour) * 100 + i32::from(minute) {
                ..600 => "凌晨",
                600..900 => "早上",
                900..1130 => "上午",
                1130..1230 => "中午",
                1230..1800 => "下午",
                _ => "晚上",
            };
            format!("{year}年{month}月{day}日{weekday}{meridiem}{twelve}点{minute:02}分")
        }
        _ => format!(
            "{weekday}, {} {day}, {year} {twelve}:{minute:02} {}",
            MONTHS[0][month - 1],
            if hour < 12 { "AM" } else { "PM" }
        ),
    }
}

/// `$from->diffInSeconds($to)`: Carbon 3's signed float, to the microsecond.
pub fn diff_in_seconds(from: Timestamp, to: Timestamp) -> f64 {
    let micros = |at: Timestamp| at.as_microsecond();
    (micros(to) - micros(from)) as f64 / 1_000_000.0
}

/// `$from->diffForHumans($to, true)` in English: the largest non-zero unit of PHP's
/// `DateTime::diff()` (weeks counted from its days), truncated, or "0 seconds".
pub fn diff_for_humans(from: Timestamp, to: Timestamp) -> String {
    let [years, months, days, hours, minutes, seconds] = diff(from, to);
    let units = [
        (years, "year"),
        (months, "month"),
        (days / 7, "week"),
        (days % 7, "day"),
        (hours, "hour"),
        (minutes, "minute"),
        (seconds, "second"),
    ];
    let (count, unit) = units.into_iter().find(|(count, _)| *count > 0).unwrap_or((0, "second"));
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// `DateTime::diff()` (timelib) of two instants, which it compares in UTC: each field's
/// difference, borrowing from the next larger one, a month's days from the months before the
/// later date's, going back.
fn diff(from: Timestamp, to: Timestamp) -> [i64; 6] {
    let (earlier, later) = if from <= to { (from, to) } else { (to, from) };
    let fields = |at: Timestamp| {
        let local = at.to_zoned_datetime(TimeZone::UTC).datetime();
        [
            i64::from(local.year()),
            i64::from(local.month()),
            i64::from(local.day()),
            i64::from(local.hour()),
            i64::from(local.minute()),
            i64::from(local.second()),
            i64::from(local.subsec_nanosecond() / 1000),
        ]
    };
    let (start, end) = (fields(earlier), fields(later));
    let [
        mut years,
        mut months,
        mut days,
        mut hours,
        mut minutes,
        mut seconds,
        mut micros,
    ] = std::array::from_fn(|index| end[index] - start[index]);
    let borrow = |value: &mut i64, size: i64, larger: &mut i64| {
        if *value < 0 {
            *value += size;
            *larger -= 1;
        }
    };
    borrow(&mut micros, 1_000_000, &mut seconds);
    borrow(&mut seconds, 60, &mut minutes);
    borrow(&mut minutes, 60, &mut hours);
    borrow(&mut hours, 24, &mut days);
    let (mut year, mut month) = (end[0], end[1]);
    while days < 0 {
        month -= 1;
        if month < 1 {
            month = 12;
            year -= 1;
        }
        days += days_in_month(year, month);
        months -= 1;
    }
    if months < 0 {
        months += 12;
        years -= 1;
    }
    [years, months, days, hours, minutes, seconds]
}

fn days_in_month(year: i64, month: i64) -> i64 {
    civil::date(year as i16, month as i8, 1).days_in_month().into()
}

#[cfg(test)]
mod tests {
    use super::{diff_for_humans, diff_in_seconds, iso_llll, parse_iso};

    fn at(text: &str) -> laravel::time::Timestamp {
        parse_iso(text).unwrap().timestamp()
    }

    #[test]
    fn formats_llll_like_carbon() {
        let format = |text: &str, locale: &str| iso_llll(&parse_iso(text).unwrap(), locale);
        assert_eq!(format("2026-11-12T19:05:00Z", "en"), "Thu, Nov 12, 2026 7:05 PM");
        assert_eq!(format("2026-03-01T00:05:00Z", "en"), "Sun, Mar 1, 2026 12:05 AM");
        assert_eq!(format("2026-03-01T00:05:00Z", "de_DE"), "So., 1. Mär 2026 00:05");
        assert_eq!(format("2026-11-12T07:05:00Z", "es"), "jue., 12 de nov. de 2026 7:05");
        assert_eq!(format("2026-11-12T19:05:00Z", "fr"), "jeu. 12 nov. 2026 19:05");
        assert_eq!(format("2026-03-01T00:30:00Z", "zh_CN"), "2026年3月1日周日凌晨12点30分");
        assert_eq!(format("2026-03-01T11:30:00Z", "zh_CN"), "2026年3月1日周日中午11点30分");
        assert_eq!(format("2026-03-01T18:00:00Z", "zh_CN"), "2026年3月1日周日晚上6点00分");
    }

    #[test]
    fn parses_the_proxys_timestamps() {
        let zoned = parse_iso("2026-12-01T16:00:05.250000+02:00").unwrap();
        assert_eq!(zoned.strftime("%Y-%m-%d %H:%M:%S").to_string(), "2026-12-01 16:00:05");
        assert_eq!(zoned.timestamp(), at("2026-12-01T14:00:05.25Z"));
        assert_eq!(at("2026-12-01 14:00:05"), at("2026-12-01T14:00:05+00:00"));
        for text in [
            "2026-12-01",
            "yesterday",
            "2026-12-01T14:00:05.",
            "2026-12-01T14:00:05+2",
            "",
        ] {
            assert!(parse_iso(text).is_none(), "{text}");
        }
    }

    #[test]
    fn describes_the_largest_unit() {
        let now = at("2026-12-01T14:23:45Z");
        let cases = [
            ("2026-12-01T14:23:45Z", "0 seconds"),
            ("2026-12-01T14:23:44.5Z", "0 seconds"),
            ("2026-12-01T14:23:44Z", "1 second"),
            ("2026-12-01T14:00:05Z", "23 minutes"),
            ("2026-12-01T13:23:46Z", "59 minutes"),
            ("2026-11-30T14:23:45Z", "1 day"),
            ("2026-11-17T14:23:45Z", "2 weeks"),
            ("2026-10-31T14:23:45Z", "1 month"),
            ("2025-12-01T14:23:45Z", "1 year"),
            ("2026-12-01T15:23:45Z", "1 hour"),
        ];
        for (from, expected) in cases {
            assert_eq!(diff_for_humans(at(from), now), expected, "{from}");
        }
        // Across month ends, the days of the months before the later date's are borrowed
        let between = |from: &str, to: &str| diff_for_humans(at(from), at(to));
        assert_eq!(between("2026-11-30T12:00:00Z", "2026-12-02T12:00:00Z"), "2 days");
        assert_eq!(between("2026-01-31T12:00:00Z", "2026-03-01T12:00:00Z"), "4 weeks");
        assert_eq!(between("2026-03-31T12:00:00Z", "2026-05-01T12:00:00Z"), "1 month");
        assert_eq!(between("2025-12-31T12:00:00Z", "2026-03-01T12:00:00Z"), "1 month");
        assert_eq!(diff_in_seconds(at("2026-12-01T14:23:40.5Z"), now), 4.5);
    }
}
