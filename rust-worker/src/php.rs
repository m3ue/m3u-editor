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

#[cfg(test)]
mod tests {
    use super::*;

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
