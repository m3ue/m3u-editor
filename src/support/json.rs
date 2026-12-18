//! JSON values as the editor's PHP handles them: `json_encode()`'s output, what decoding into
//! arrays leaves (PHP arrays and their keys), `(string)`, loose `==` and `filled()`.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use super::numbers::{float_to_string, numeric};
use super::strings::falsy;

/// `json_encode($value, JSON_UNESCAPED_UNICODE)`: serde's output plus PHP's escaped `/` and
/// its escaped U+2028 / U+2029 (still escaped without `JSON_UNESCAPED_LINE_TERMINATORS`).
/// Those characters only ever appear inside JSON strings, so replacing them is safe.
pub fn json_encode(value: &impl Serialize) -> String {
    php_encode(value)
        .replace('/', "\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `json_encode($value, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)`: serde's output with
/// PHP's whole floats and its escaped U+2028 / U+2029.
pub fn json_encode_unescaped(value: &impl Serialize) -> String {
    php_encode(value)
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// `json_encode($value, JSON_UNESCAPED_SLASHES)`: non-ASCII escaped, `/` kept. A `\/` in the
/// escaped output only ever stands for a `/` (backslashes themselves are doubled).
pub fn json_encode_unescaped_slashes(value: &impl Serialize) -> String {
    json_encode_ascii(value).replace("\\/", "/")
}

/// `json_encode($value)` with no flags, as Eloquent's `array` cast stores it: escaped `/`,
/// and every non-ASCII character as `\uXXXX` (UTF-16, so astral characters as a pair).
pub fn json_encode_ascii(value: &impl Serialize) -> String {
    let encoded = php_encode(value);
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

/// serde's JSON with whole floats written as PHP writes them (`5000.0` as `5000`, without
/// `JSON_PRESERVE_ZERO_FRACTION`).
fn php_encode(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(mut value) => {
            whole_floats(&mut value);
            serde_json::to_string(&value).unwrap_or_else(|_| "{}".into())
        }
        Err(_) => "{}".into(),
    }
}

fn whole_floats(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            if let Some(float) = number.as_f64()
                && float.fract() == 0.0
                && float.abs() < 1e15
            {
                *value = Value::from(float as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(whole_floats),
        Value::Object(map) => map.values_mut().for_each(whole_floats),
        _ => {}
    }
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

    /// The entries in order.
    pub fn iter(&self) -> impl Iterator<Item = (&Key, &V)> {
        self.entries.iter().map(|(key, value)| (key, value))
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

/// PHP truthiness of a decoded value (`!empty($value)`).
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !falsy(text),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Laravel's `blank()` of a decoded value (a missing one is blank).
pub fn blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(string)) => string.trim().is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

/// PHP's `is_numeric()` of a decoded value.
pub fn is_numeric(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(text) => numeric(text).is_some(),
        _ => false,
    }
}

/// PHP's `(int)` of a decoded value: floats truncated (0 when not finite), strings by their
/// leading number, arrays 1 unless empty.
pub fn int(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Bool(flag) => i64::from(*flag),
        Value::Number(number) => number.as_i64().unwrap_or_else(|| {
            number
                .as_f64()
                .map_or(0, |float| if float.is_finite() { float as i64 } else { 0 })
        }),
        Value::String(text) => super::numbers::int(text),
        Value::Array(items) => i64::from(!items.is_empty()),
        Value::Object(fields) => i64::from(!fields.is_empty()),
    }
}

/// PHP's `(float)` of a decoded value.
pub fn float(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::String(text) => super::numbers::float(text),
        Value::Array(items) => f64::from(u8::from(!items.is_empty())),
        Value::Object(fields) => f64::from(u8::from(!fields.is_empty())),
        Value::Null => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_encode_ascii_escapes_like_php() {
        let value = serde_json::json!({"a/b": "caf\u{e9} \u{1f600}", "n": [1, "x\ty", 5000.0, 1.5]});
        assert_eq!(
            json_encode_ascii(&value),
            "{\"a\\/b\":\"caf\\u00e9 \\ud83d\\ude00\",\"n\":[1,\"x\\ty\",5000,1.5]}"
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
