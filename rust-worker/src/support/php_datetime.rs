//! The year PHP's `new DateTime($text)` reads from the release dates providers send. The
//! formats are the ones providers use; text PHP would reject (or that this doesn't know) has
//! no year.

use laravel::time::civil;

/// `(int) (new DateTime($text))->format('Y')`, with `today` for the formats PHP completes from
/// the current date.
pub fn year(text: &str, today: civil::Date) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(i64::from(today.year()));
    }
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());

    // A bare four digits is a time (HHMM) when it can be one, else a year
    if text.len() == 4 && digits(text) {
        let (hours, minutes): (u32, u32) = (text[..2].parse().ok()?, text[2..].parse().ok()?);
        return Some(if hours < 24 && minutes < 60 {
            i64::from(today.year())
        } else {
            text.parse().ok()?
        });
    }

    // ISO dates (with an optional time): month and day overflow roll over, as PHP's do
    let date_part = text.split(['T', ' ']).next().unwrap_or(text);
    let parts: Vec<&str> = date_part.split('-').collect();
    if parts.len() == 3
        && parts[0].len() == 4
        && parts.iter().all(|part| digits(part))
        && parts[1].len() <= 2
        && parts[2].len() <= 2
    {
        return rolled_year(parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?);
    }
    if parts.len() == 2 && parts[0].len() == 4 && digits(parts[0]) && digits(parts[1]) && parts[1].len() <= 2 {
        return rolled_year(parts[0].parse().ok()?, parts[1].parse().ok()?, 1);
    }

    // Day-first (`-`, `.`) and month-first (`/`) dates, and year-first slashes
    for separator in ['-', '.', '/'] {
        let parts: Vec<&str> = date_part.split(separator).collect();
        if parts.len() == 3 && parts.iter().all(|part| digits(part)) {
            if parts[2].len() == 4 && parts[0].len() <= 2 && parts[1].len() <= 2 {
                let (day, month) = if separator == '/' {
                    (parts[1].parse().ok()?, parts[0].parse().ok()?)
                } else {
                    (parts[0].parse().ok()?, parts[1].parse().ok()?)
                };
                return rolled_year(parts[2].parse().ok()?, month, day);
            }
            if separator == '/' && parts[0].len() == 4 && parts[1].len() <= 2 && parts[2].len() <= 2 {
                return rolled_year(parts[0].parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?);
            }
        }
    }

    // Written dates ("12 May 2019", "May 12, 2019", "Sun, 12 May 2019 10:00:00"): a month name
    // and a four-digit year
    let lower = text.to_ascii_lowercase();
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let has_month = lower
        .split(|character: char| !character.is_ascii_alphabetic())
        .any(|word| word.len() >= 3 && months.iter().any(|month| word.starts_with(month)));
    if has_month {
        return lower
            .split(|character: char| !character.is_ascii_digit())
            .find(|word| word.len() == 4)
            .and_then(|year| year.parse().ok());
    }
    None
}

/// The year of `year-month-day` after PHP rolls an out-of-range month or day over.
fn rolled_year(year: i64, month: i64, day: i64) -> Option<i64> {
    let start = civil::date(i16::try_from(year).ok()?, 1, 1);
    let rolled = start
        .checked_add(laravel::time::Span::new().months(month - 1))
        .ok()?
        .checked_add(laravel::time::Span::new().days(day - 1))
        .ok()?;
    Some(i64::from(rolled.year()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_years_like_php() {
        let today = civil::date(2026, 12, 4);
        assert_eq!(year("2019-05-12", today), Some(2019));
        assert_eq!(year("2019-05-12 10:00:00", today), Some(2019));
        assert_eq!(year("2019-00-00", today), Some(2018));
        assert_eq!(year("12-05-2019", today), Some(2019));
        assert_eq!(year("12.05.2019", today), Some(2019));
        assert_eq!(year("05/12/2019", today), Some(2019));
        assert_eq!(year("2019", today), Some(2026));
        assert_eq!(year("1999", today), Some(1999));
        assert_eq!(year("12 May 2019", today), Some(2019));
        assert_eq!(year("May 12, 2019", today), Some(2019));
        assert_eq!(year("not a date", today), None);
    }
}
