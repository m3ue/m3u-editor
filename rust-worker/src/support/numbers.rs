//! Numbers as the editor's PHP handles them: `(int)` and `is_numeric()` of strings, `(string)`
//! of a float and PHP 8.4's `round()`.

/// PHP's `(int)` cast of a string: the leading numeric part (whitespace, sign, digits,
/// fraction and exponent) truncated toward zero, saturating at the `int` range.
pub fn int(value: &str) -> i64 {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0B' | b'\x0C') {
        i += 1;
    }
    let start = i;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let mut integer_digits = i - digits_start;
    let mut is_float = false;
    if i < bytes.len() && bytes[i] == b'.' {
        let fraction_start = i + 1;
        let mut j = fraction_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if integer_digits > 0 || j > fraction_start {
            is_float = true;
            integer_digits += j - fraction_start;
            i = j;
        }
    }
    if integer_digits == 0 {
        return 0;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        let exponent_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exponent_start {
            is_float = true;
            i = j;
        }
    }

    let numeric = &value[start..i];
    if is_float {
        let float: f64 = numeric.parse().unwrap_or(0.0);
        if float.is_finite() { float.trunc() as i64 } else { 0 }
    } else {
        numeric
            .parse::<i64>()
            .unwrap_or(if numeric.starts_with('-') { i64::MIN } else { i64::MAX })
    }
}

/// PHP's `(string)` of a float: `%.14G` (the `precision` ini), with `.0` added to a
/// one-digit scientific mantissa (`1.0E+15`) and `-0` kept.
pub fn float_to_string(value: f64) -> String {
    if value.is_nan() {
        return "NAN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "INF".into() } else { "-INF".into() };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }

    // 14 significant digits, then the exponent of the rounded value
    let scientific = format!("{value:.13e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let sign = if negative { "-" } else { "" };

    if !(-4..14).contains(&exponent) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { "0" } else { rest };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        return format!("{sign}{first}.{rest}E{exponent_sign}{}", exponent.abs());
    }

    if exponent < 0 {
        let zeros = "0".repeat((-exponent - 1) as usize);
        return format!("{sign}0.{zeros}{digits}");
    }
    let integer_len = exponent as usize + 1;
    if digits.len() <= integer_len {
        format!("{sign}{digits}{}", "0".repeat(integer_len - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..integer_len], &digits[integer_len..])
    }
}

/// A string PHP 8 treats as numeric (leading/trailing whitespace allowed), as a number.
pub fn numeric(value: &str) -> Option<f64> {
    let trimmed = value.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let body = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(at) => (&body[..at], Some(&body[at + 1..])),
        None => (body, None),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits_ok = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (integer.is_empty() && fraction.is_empty()) || !digits_ok(integer) || !digits_ok(fraction) {
        return None;
    }
    if mantissa.ends_with('.') && integer.is_empty() {
        return None;
    }
    if let Some(exponent) = exponent {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        if exponent.is_empty() || !digits_ok(exponent) {
            return None;
        }
    }
    trimmed.parse::<f64>().ok()
}

/// `round($value, $places)` (PHP 8.4, half away from zero): the value's decimal digits as
/// written decide, not the double's binary expansion.
pub fn round(value: f64, places: i32) -> f64 {
    if !value.is_finite() || value == 0.0 {
        return value;
    }
    let exponent = 10f64.powi(places.abs());
    let scaled = if places > 0 { value * exponent } else { value / exponent };
    let integral = if value >= 0.0 { scaled.floor() } else { scaled.ceil() };
    let back = if places > 0 {
        integral / exponent
    } else {
        integral * exponent
    };
    if back == value {
        return value;
    }
    let half = integral + 0.5f64.copysign(integral);
    let edge = if places > 0 {
        (half / exponent).abs()
    } else {
        (half * exponent).abs()
    };
    let rounded = if value.abs() >= edge {
        integral + 1f64.copysign(integral)
    } else {
        integral
    };
    if places > 0 {
        rounded / exponent
    } else {
        rounded * exponent
    }
}

/// `number_format($value, $decimals)`: rounded as `round()` does, with `,` between thousands
/// and `.` before the decimals (no minus sign on a value that rounds to zero).
pub fn number_format(value: f64, decimals: usize) -> String {
    let rounded = round(value, decimals as i32);
    let text = format!("{:.*}", decimals, rounded.abs());
    let (whole, fraction) = text
        .split_once('.')
        .map_or((text.as_str(), None), |(whole, fraction)| (whole, Some(fraction)));
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if rounded < 0.0 { "-" } else { "" };
    match fraction {
        Some(fraction) => format!("{sign}{grouped}.{fraction}"),
        None => format!("{sign}{grouped}"),
    }
}

/// PHP's `(float)` of a string: its leading number (after ASCII whitespace), else 0.
pub fn float(value: &str) -> f64 {
    let trimmed = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let mut end = 0;
    let bytes = trimmed.as_bytes();
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exponent = false;
    while end < bytes.len() {
        match bytes[end] {
            b'+' | b'-' if end == 0 || matches!(bytes[end - 1], b'e' | b'E') => {}
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot && !seen_exponent => seen_dot = true,
            b'e' | b'E' if seen_digit && !seen_exponent => seen_exponent = true,
            _ => break,
        }
        end += 1;
    }
    let mut candidate = &trimmed[..end];
    while !candidate.is_empty() {
        if let Ok(float) = candidate.parse::<f64>() {
            return float;
        }
        candidate = &candidate[..candidate.len() - 1];
    }
    0.0
}

/// The stream monitor's `formatBytes()`: 1024-based units to two decimals ("1.5 KB").
pub fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value > 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{} {}", float_to_string(round(value, 2)), UNITS[unit])
}

/// Laravel's `Number::fileSize($bytes, precision: $precision)`: 1024-based units, each step
/// while the next is above 0.9, to `precision` decimals ("1.5 GB").
pub fn file_size(bytes: i64, precision: usize) -> String {
    const UNITS: [&str; 9] = ["B", "KB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value / 1024.0 > 0.9 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{} {}", number_format(value, precision), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_sizes_as_laravel_formats_them() {
        assert_eq!(file_size(0, 1), "0.0 B");
        assert_eq!(file_size(1_536, 1), "1.5 KB");
        assert_eq!(file_size(1_000, 1), "1.0 KB");
        assert_eq!(file_size(5 * 1_073_741_824, 1), "5.0 GB");
    }

    #[test]
    fn round_matches_php_84() {
        assert_eq!(round(0.285, 2), 0.29);
        assert_eq!(round(1.955, 2), 1.96);
        assert_eq!(round(33.333333, 1), 33.3);
        assert_eq!(round(-2.5, 0), -3.0);
        assert_eq!(round(66.66666666666667, 1), 66.7);
    }

    #[test]
    fn formats_numbers_like_number_format() {
        for (value, expected) in [
            (0.0, "0.00"),
            (1.0, "1.00"),
            (2.0 / 3.0, "0.67"),
            (1234567.891, "1,234,567.89"),
            (999.995, "1,000.00"),
            (-0.001, "0.00"),
            (-1234.5, "-1,234.50"),
        ] {
            assert_eq!(number_format(value, 2), expected, "{value}");
        }
        assert_eq!(number_format(1234.5, 0), "1,235");
    }

    #[test]
    fn converts_floats_like_php_strings() {
        // PHP 8.4: (string) $float with precision=14
        for (value, expected) in [
            (0.1 + 0.2, "0.3"),
            (1e15, "1.0E+15"),
            (1e14, "1.0E+14"),
            (12345678901234.0, "12345678901234"),
            (7.0, "7"),
            (1e-5, "1.0E-5"),
            (0.0001, "0.0001"),
            (-0.0, "-0"),
            (123456789012345678.0, "1.2345678901235E+17"),
            (1.5e300, "1.5E+300"),
            (7.25, "7.25"),
            (-3.5, "-3.5"),
            (3.3333333333333335, "3.3333333333333"),
        ] {
            assert_eq!(float_to_string(value), expected, "{value:?}");
        }
    }

    #[test]
    fn casts_strings_like_php_int() {
        // Expectations from PHP 8.4: (int) ($value ?: 0)
        for (value, expected) in [
            ("12", 12),
            (" 12", 12),
            ("12px", 12),
            ("1e3", 1000),
            ("1.9", 1),
            ("-5", -5),
            ("+7", 7),
            ("abc", 0),
            ("", 0),
            ("0x1A", 0),
            ("99999999999999999999", i64::MAX),
            ("  -3.7e1x", -37),
            (".5", 0),
            ("1e", 1),
            ("\n42", 42),
        ] {
            assert_eq!(int(value), expected, "(int) {value:?}");
        }
    }
}
