//! PHP semantics the ported jobs must reproduce exactly, so their output matches what the
//! editor's PHP code writes and reads (see the parity fixtures in `tests/Fixtures/`).

use std::collections::HashMap;

use serde::Serialize;

/// PHP's default `trim()` character set: space, `\t`, `\n`, `\r`, `\0` and `\x0B`.
pub fn trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// PHP truthiness of a string: `""` and `"0"` are false.
pub fn falsy(value: &str) -> bool {
    value.is_empty() || value == "0"
}

/// `$value ?: ''` for a string that may be falsy.
pub fn or_empty(value: &str) -> &str {
    if falsy(value) { "" } else { value }
}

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

/// `json_encode($value, JSON_UNESCAPED_UNICODE)`: serde's output plus PHP's escaped `/` and
/// its escaped U+2028 / U+2029 (still escaped without `JSON_UNESCAPED_LINE_TERMINATORS`).
/// Those characters only ever appear inside JSON strings, so replacing them is safe.
pub fn json_encode(value: &impl Serialize) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "{}".into())
        .replace('/', "\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `json_encode($value)` with no flags, as Eloquent's `array` cast stores it: escaped `/`,
/// and every non-ASCII character as `\uXXXX` (UTF-16, so astral characters as a pair).
pub fn json_encode_ascii(value: &impl Serialize) -> String {
    let encoded = serde_json::to_string(value).unwrap_or_else(|_| "{}".into());
    let mut escaped = String::with_capacity(encoded.len());
    for character in encoded.chars() {
        match character {
            '/' => escaped.push_str("\\/"),
            character if character.is_ascii() => escaped.push(character),
            character => {
                let mut units = [0u16; 2];
                for unit in character.encode_utf16(&mut units) {
                    escaped.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    escaped
}

/// `json_decode($json, true)` then back: what PHP holds after decoding into arrays. An empty
/// object becomes `[]`, and an object keyed exactly "0".."n-1" in order becomes a list.
pub fn decoded_as_array(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(decoded_as_array).collect()),
        Value::Object(map) => {
            let is_list = map.keys().enumerate().all(|(index, key)| *key == index.to_string());
            if is_list {
                Value::Array(map.into_iter().map(|(_, item)| decoded_as_array(item)).collect())
            } else {
                Value::Object(
                    map.into_iter()
                        .map(|(key, item)| (key, decoded_as_array(item)))
                        .collect(),
                )
            }
        }
        // PHP holds a float, which json_encode() (without JSON_PRESERVE_ZERO_FRACTION)
        // writes without its zero fraction: 8.0 is stored as 8
        Value::Number(number) if !number.is_i64() && !number.is_u64() => match number.as_f64() {
            Some(float) if float.is_finite() && float.fract() == 0.0 && float.abs() < 1e15 => Value::from(float as i64),
            _ => Value::Number(number),
        },
        value => value,
    }
}

/// A PHP array key: numeric-looking strings ("12", "-3", but not "012" or "-0") become ints.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Int(i64),
    Str(String),
}

impl Key {
    pub fn from_php_string(value: &str) -> Self {
        let digits = value.strip_prefix('-').unwrap_or(value);
        let canonical = !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && (digits == "0" || !digits.starts_with('0'))
            && value != "-0";

        match value.parse::<i64>() {
            Ok(int) if canonical => Key::Int(int),
            _ => Key::Str(value.to_string()),
        }
    }
}

/// An ordered PHP array with `$array[$key] = $value`, `array_merge()` and `json_encode()`.
#[derive(Debug, Clone)]
pub struct Array<V> {
    entries: Vec<(Key, V)>,
    positions: HashMap<Key, usize>,
}

impl<V> Default for Array<V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            positions: HashMap::new(),
        }
    }
}

impl<V: Serialize> Array<V> {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `$array[$key] = $value`: replaces in place, or appends.
    pub fn set(&mut self, key: Key, value: V) {
        match self.positions.get(&key) {
            Some(&position) => self.entries[position].1 = value,
            None => {
                self.positions.insert(key.clone(), self.entries.len());
                self.entries.push((key, value));
            }
        }
    }

    /// `array_merge($this, $other)`: int keys renumbered from 0, string keys overwritten in place.
    pub fn merge(self, other: Self) -> Self {
        let mut merged = Self::default();
        let mut next = 0;
        for (key, value) in self.entries.into_iter().chain(other.entries) {
            match key {
                Key::Int(_) => {
                    merged.set(Key::Int(next), value);
                    next += 1;
                }
                key @ Key::Str(_) => merged.set(key, value),
            }
        }
        merged
    }

    /// `json_encode()`: a list when the keys are exactly 0..n in order, otherwise an object.
    pub fn json_encode(&self) -> String {
        let is_list = self
            .entries
            .iter()
            .enumerate()
            .all(|(index, (key, _))| *key == Key::Int(index as i64));

        let items: Vec<String> = self
            .entries
            .iter()
            .map(|(key, value)| {
                let value = json_encode(value);
                if is_list {
                    value
                } else {
                    let key = match key {
                        Key::Int(int) => int.to_string(),
                        Key::Str(string) => string.clone(),
                    };
                    format!("{}:{value}", json_encode(&key))
                }
            })
            .collect();

        if is_list {
            format!("[{}]", items.join(","))
        } else {
            format!("{{{}}}", items.join(","))
        }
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

/// PHP's `(string)` of a decoded JSON value: `null` and `false` are `""`, `true` is `"1"`,
/// and arrays/objects are `"Array"` (PHP warns, but the value is what gets written).
pub fn to_string(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "1".into(),
        Value::Number(number) => match (number.as_i64(), number.as_u64()) {
            (Some(int), _) => int.to_string(),
            (None, Some(uint)) => float_to_string(uint as f64),
            _ => float_to_string(number.as_f64().unwrap_or(0.0)),
        },
        Value::String(string) => string.clone(),
        Value::Array(_) | Value::Object(_) => "Array".into(),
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

/// PHP 8's loose `==` between two decoded JSON values (as `Collection::firstWhere()` and
/// `in_array()` compare them).
pub fn loose_eq(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    use serde_json::Value;

    let truthy = |value: &Value| match value {
        Value::Null => false,
        Value::Bool(bool) => *bool,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(string) => !falsy(string),
        Value::Array(items) => !items.is_empty(),
        Value::Object(_) => true,
    };
    let number = |value: &Value| value.as_f64();

    match (left, right) {
        (Value::Bool(_), _) | (_, Value::Bool(_)) => truthy(left) == truthy(right),
        (Value::Null, Value::Null) => true,
        (Value::Null, Value::String(string)) | (Value::String(string), Value::Null) => string.is_empty(),
        (Value::Null, other) | (other, Value::Null) => !truthy(other),
        (Value::Number(_), Value::Number(_)) => number(left) == number(right),
        (Value::Number(int), Value::String(string)) | (Value::String(string), Value::Number(int)) => {
            match numeric(string) {
                Some(float) => int.as_f64() == Some(float),
                None => to_string(&Value::Number(int.clone())) == *string,
            }
        }
        (Value::String(a), Value::String(b)) => match (numeric(a), numeric(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
        // PHP arrays: the same keys (in any order) with loosely equal values; a list's keys
        // are its indexes
        (Value::Array(_) | Value::Object(_), Value::Array(_) | Value::Object(_)) => {
            let entries = |value: &Value| -> Vec<(String, Value)> {
                match value {
                    Value::Array(items) => items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (index.to_string(), item.clone()))
                        .collect(),
                    Value::Object(map) => map.iter().map(|(key, item)| (key.clone(), item.clone())).collect(),
                    _ => Vec::new(),
                }
            };
            let (a, b) = (entries(left), entries(right));
            a.len() == b.len()
                && a.iter().all(|(key, x)| {
                    b.iter()
                        .find(|(other, _)| other == key)
                        .is_some_and(|(_, y)| loose_eq(x, y))
                })
        }
        _ => false,
    }
}

/// Laravel's `filled()` for a decoded JSON value: not null, and not a blank string or empty array.
pub fn filled(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::Null => false,
        Value::String(string) => !string.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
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

/// `str_ireplace($find, $replace, $subject)`: ASCII-only case folding, left to right.
pub fn str_ireplace(find: &str, replace: &str, subject: &str) -> String {
    if find.is_empty() {
        return subject.to_string();
    }
    let haystack = subject.to_ascii_lowercase();
    let needle = find.to_ascii_lowercase();
    let mut result = String::with_capacity(subject.len());
    let mut last = 0;
    for (at, _) in haystack.match_indices(&needle) {
        result.push_str(&subject[last..at]);
        result.push_str(replace);
        last = at + find.len();
    }
    result.push_str(&subject[last..]);
    result
}

/// The code points `mb_strwidth()` counts as two columns (East Asian Wide and Fullwidth), as
/// PHP 8.4's mbstring table has them (generated from `mb_strwidth()` over every code point).
const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x231A, 0x231B),
    (0x2329, 0x232A),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x25FD, 0x25FE),
    (0x2614, 0x2615),
    (0x2630, 0x2637),
    (0x2648, 0x2653),
    (0x267F, 0x267F),
    (0x268A, 0x268F),
    (0x2693, 0x2693),
    (0x26A1, 0x26A1),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D4, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26FA, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x270A, 0x270B),
    (0x2728, 0x2728),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3),
    (0x2F00, 0x2FD5),
    (0x2FF0, 0x303E),
    (0x3041, 0x3096),
    (0x3099, 0x30FF),
    (0x3105, 0x312F),
    (0x3131, 0x318E),
    (0x3190, 0x31E5),
    (0x31EF, 0x321E),
    (0x3220, 0x3247),
    (0x3250, 0xA48C),
    (0xA490, 0xA4C6),
    (0xA960, 0xA97C),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE10, 0xFE19),
    (0xFE30, 0xFE52),
    (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B),
    (0xFF01, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x16FE0, 0x16FE4),
    (0x16FF0, 0x16FF1),
    (0x17000, 0x187F7),
    (0x18800, 0x18CD5),
    (0x18CFF, 0x18D08),
    (0x1AFF0, 0x1AFF3),
    (0x1AFF5, 0x1AFFB),
    (0x1AFFD, 0x1AFFE),
    (0x1B000, 0x1B122),
    (0x1B132, 0x1B132),
    (0x1B150, 0x1B152),
    (0x1B155, 0x1B155),
    (0x1B164, 0x1B167),
    (0x1B170, 0x1B2FB),
    (0x1D300, 0x1D356),
    (0x1D360, 0x1D376),
    (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F200, 0x1F202),
    (0x1F210, 0x1F23B),
    (0x1F240, 0x1F248),
    (0x1F250, 0x1F251),
    (0x1F260, 0x1F265),
    (0x1F300, 0x1F320),
    (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C),
    (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA),
    (0x1F3CF, 0x1F3D3),
    (0x1F3E0, 0x1F3F0),
    (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F43E),
    (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC),
    (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F57A, 0x1F57A),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F),
    (0x1F680, 0x1F6C5),
    (0x1F6CC, 0x1F6CC),
    (0x1F6D0, 0x1F6D2),
    (0x1F6D5, 0x1F6D7),
    (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC),
    (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C),
    (0x1FA80, 0x1FA89),
    (0x1FA8F, 0x1FAC6),
    (0x1FACE, 0x1FADC),
    (0x1FADF, 0x1FAE9),
    (0x1FAF0, 0x1FAF8),
    (0x20000, 0x2FFFD),
    (0x30000, 0x3FFFD),
];

/// `mb_strwidth()` of one character.
fn char_width(character: char) -> usize {
    let code = character as u32;
    let wide = WIDE
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok();
    if wide { 2 } else { 1 }
}

/// `Str::limit($value, $limit, '')`: the value when its `mb_strwidth()` fits, otherwise the
/// longest prefix that fits (`mb_strimwidth()`), right-trimmed.
pub fn str_limit(value: &str, limit: usize) -> String {
    if value.chars().map(char_width).sum::<usize>() <= limit {
        return value.to_string();
    }
    let mut width = 0;
    let mut end = 0;
    for (at, character) in value.char_indices() {
        width += char_width(character);
        if width > limit {
            break;
        }
        end = at + character.len_utf8();
    }
    value[..end]
        .trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .to_string()
}

#[cfg(test)]
mod tests {

    #[test]
    fn round_matches_php_84() {
        assert_eq!(round(0.285, 2), 0.29);
        assert_eq!(round(1.955, 2), 1.96);
        assert_eq!(round(33.333333, 1), 33.3);
        assert_eq!(round(-2.5, 0), -3.0);
        assert_eq!(round(66.66666666666667, 1), 66.7);
    }

    #[test]
    fn str_limit_measures_width_like_mbstring() {
        assert_eq!(str_limit("abc", 3), "abc");
        assert_eq!(str_limit("abcd", 3), "abc");
        // Wide characters count two columns, and a trailing space is trimmed
        assert_eq!(str_limit("日本語テレビ", 5), "日本");
        assert_eq!(str_limit("ab cd", 3), "ab");
        assert_eq!(str_limit("✓✓✓", 2), "✓✓");
    }
    use super::*;

    #[test]
    fn json_encode_ascii_escapes_like_php() {
        let value = serde_json::json!({"a/b": "caf\u{e9} \u{1f600}", "n": [1, "x\ty"]});
        assert_eq!(
            json_encode_ascii(&value),
            "{\"a\\/b\":\"caf\\u00e9 \\ud83d\\ude00\",\"n\":[1,\"x\\ty\"]}"
        );
    }

    #[test]
    fn decoded_floats_lose_their_zero_fraction() {
        assert_eq!(
            decoded_as_array(serde_json::json!({"a": 8.0, "b": 7.5})).to_string(),
            "{\"a\":8,\"b\":7.5}"
        );
    }

    #[test]
    fn decoded_as_array_turns_empty_and_list_objects_into_arrays() {
        let value = serde_json::json!({"tags": {}, "list": {"0": "a", "1": "b"}, "map": {"1": "a"}});
        assert_eq!(
            decoded_as_array(value),
            serde_json::json!({"tags": [], "list": ["a", "b"], "map": {"1": "a"}})
        );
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
    fn compares_loosely_like_php() {
        use serde_json::json;
        for (left, right, expected) in [
            (json!("5"), json!(5), true),
            (json!("05"), json!("5"), true),
            (json!("5 "), json!(5), true),
            (json!("abc"), json!(0), false),
            (json!(null), json!(""), true),
            (json!(null), json!("0"), false),
            (json!(null), json!(0), true),
            (json!("1e1"), json!("10"), true),
            (json!("x"), json!("X"), false),
            (json!(true), json!("a"), true),
        ] {
            assert_eq!(loose_eq(&left, &right), expected, "{left} == {right}");
        }
    }

    #[test]
    fn replaces_case_insensitively_like_php() {
        assert_eq!(
            str_ireplace("HTTP://", "https://", "http://a/HTTP://b"),
            "https://a/https://b"
        );
        assert_eq!(str_ireplace("É", "x", "éÉ"), "éx");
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

    #[test]
    fn encodes_json_like_php() {
        // PHP: json_encode([...], JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE)
        assert_eq!(
            json_encode(&["a/b", "\u{2028}x\u{2029}", "é", "\x7f", "\x1f", "tab\t"]),
            "[\"a\\/b\",\"\\u2028x\\u2029\",\"é\",\"\x7f\",\"\\u001f\",\"tab\\t\"]"
        );
    }

    #[test]
    fn merges_and_encodes_arrays_like_php() {
        let mut list = Array::default();
        list.set(Key::from_php_string("0"), 1);
        list.set(Key::from_php_string("1"), 2);
        assert_eq!(list.json_encode(), "[1,2]");

        // PHP: array_merge(["5" => "x", "b" => "y"], ["5" => "z", "b" => "w", "007" => "q"])
        let mut existing = Array::default();
        existing.set(Key::from_php_string("5"), "x");
        existing.set(Key::from_php_string("b"), "y");
        let mut batch = Array::default();
        batch.set(Key::from_php_string("5"), "z");
        batch.set(Key::from_php_string("b"), "w");
        batch.set(Key::from_php_string("007"), "q");
        assert_eq!(
            existing.merge(batch).json_encode(),
            r#"{"0":"x","b":"w","1":"z","007":"q"}"#
        );
    }

    #[test]
    fn canonicalizes_keys_like_php() {
        assert_eq!(Key::from_php_string("42"), Key::Int(42));
        assert_eq!(Key::from_php_string("-3"), Key::Int(-3));
        assert_eq!(Key::from_php_string("0"), Key::Int(0));
        assert_eq!(Key::from_php_string("007"), Key::Str("007".into()));
        assert_eq!(Key::from_php_string("-0"), Key::Str("-0".into()));
        assert_eq!(Key::from_php_string(" 1"), Key::Str(" 1".into()));
        assert_eq!(
            Key::from_php_string("99999999999999999999"),
            Key::Str("99999999999999999999".into())
        );
    }
}
