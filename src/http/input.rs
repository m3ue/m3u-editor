//! A request's input as Laravel's `$request->input()` reads it: the body (JSON when the
//! request says so, else the form) over the query string, each parsed as PHP's `parse_str()`
//! does, so `a[]=1&a[]=2` and `a[k]=v` become arrays.

use serde_json::{Map, Value};

use crate::support::json;

/// The merged input: JSON values from a JSON body, strings (and arrays of them) otherwise.
#[derive(Debug, Default, Clone)]
pub struct Input(Map<String, Value>);

impl Input {
    /// `$request->input()`: `getInputSource()->all() + $request->query->all()`.
    pub fn new(query: &str, content_type: Option<&str>, body: &[u8], method_is_read: bool) -> Self {
        let is_json = content_type.is_some_and(|value| value.contains("/json") || value.contains("+json"));
        let source = if is_json {
            match serde_json::from_slice::<Value>(body) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            }
        } else if method_is_read {
            parse_str(query)
        } else if content_type.is_some_and(|value| value.starts_with("application/x-www-form-urlencoded")) {
            parse_str(&String::from_utf8_lossy(body))
        } else {
            Map::new()
        };

        let mut merged = source;
        for (key, value) in parse_str(query) {
            merged.entry(key).or_insert(value);
        }
        Self(merged)
    }

    /// `$request->merge([$key => $value])`.
    pub fn merge(&mut self, key: &str, value: Value) {
        self.0.insert(key.to_owned(), value);
    }

    /// An input built from values (tests and internal calls).
    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    /// `$request->input($key)`, with dot notation into arrays.
    pub fn get(&self, key: &str) -> Option<&Value> {
        let mut parts = key.split('.');
        let mut value = self.0.get(parts.next()?)?;
        for part in parts {
            value = match value {
                Value::Object(map) => map.get(part)?,
                Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(value)
    }

    /// `(string) $request->input($key, $default)`: scalars as PHP casts them, arrays as
    /// `"Array"`.
    pub fn string(&self, key: &str) -> Option<String> {
        self.get(key).map(|value| match value {
            Value::Null => String::new(),
            Value::Array(_) | Value::Object(_) => "Array".into(),
            value => json::to_string(value),
        })
    }

    /// The value as a string when it is a scalar string or number (`is_string`-ish reads).
    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    /// `$request->filled($key)`.
    pub fn filled(&self, key: &str) -> bool {
        self.get(key).is_some_and(json::filled)
    }

    /// `$request->boolean($key)`: `FILTER_VALIDATE_BOOLEAN`'s true values.
    pub fn boolean(&self, key: &str) -> bool {
        match self.get(key) {
            Some(Value::Bool(flag)) => *flag,
            Some(Value::Number(number)) => number.as_f64() == Some(1.0),
            Some(Value::String(text)) => {
                matches!(text.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
            }
            _ => false,
        }
    }

    /// `$request->has($key)`.
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// `$request->all()`.
    pub fn all(&self) -> &Map<String, Value> {
        &self.0
    }
}

/// PHP's `parse_str()`: `+` and `%XX` decoded, spaces and dots in the top-level name turned
/// into underscores, and bracketed keys nested (`a[]` appends, `a[k]` keys).
pub fn parse_str(query: &str) -> Map<String, Value> {
    let mut root = Value::Object(Map::new());
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = urldecode(key);
        let key = key.trim_start_matches(' ');
        let value = Value::String(urldecode(value));

        let (name, rest) = match key.find('[') {
            Some(bracket) if bracket > 0 => (&key[..bracket], &key[bracket..]),
            _ => (key, ""),
        };
        if name.is_empty() {
            continue;
        }
        let mut name: String = name
            .chars()
            .map(|character| {
                if character == ' ' || character == '.' {
                    '_'
                } else {
                    character
                }
            })
            .collect();

        // The bracketed segments; an unclosed bracket ends them (and PHP turns its `[` into `_`)
        let mut segments = Vec::new();
        let mut remaining = rest;
        while let Some(stripped) = remaining.strip_prefix('[') {
            match stripped.find(']') {
                Some(close) => {
                    segments.push(stripped[..close].to_owned());
                    remaining = &stripped[close + 1..];
                }
                None => {
                    if segments.is_empty() {
                        name.push('_');
                        name.push_str(stripped);
                    }
                    break;
                }
            }
        }

        insert(&mut root, &name, &segments, value);
    }
    match root {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn insert(root: &mut Value, name: &str, segments: &[String], value: Value) {
    let Value::Object(map) = root else {
        return;
    };
    if segments.is_empty() {
        map.insert(name.to_owned(), value);
        return;
    }
    let slot = map.entry(name.to_owned()).or_insert_with(|| Value::Object(Map::new()));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    let mut current = slot;
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        let Value::Object(map) = current else {
            return;
        };
        let key = if segment.is_empty() {
            // `[]` appends at the next integer key
            let next = map
                .keys()
                .filter_map(|key| key.parse::<i64>().ok())
                .max()
                .map_or(0, |max| max + 1);
            next.to_string()
        } else {
            segment.clone()
        };
        if last {
            map.insert(key, value);
            return;
        }
        let entry = map.entry(key).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        current = entry;
    }
}

/// Turns PHP arrays with keys `0..n` in order into JSON lists, as `json_encode()` would show
/// them and as list checks (`array_is_list`) see them.
pub fn listify(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let is_list = map.keys().enumerate().all(|(index, key)| key == &index.to_string());
            if is_list && !map.is_empty() {
                Value::Array(map.into_iter().map(|(_, value)| listify(value)).collect())
            } else {
                Value::Object(map.into_iter().map(|(key, value)| (key, listify(value))).collect())
            }
        }
        Value::Array(items) => Value::Array(items.into_iter().map(listify).collect()),
        value => value,
    }
}

/// `urldecode()`: `+` as a space and `%XX` escapes (invalid ones kept), as lossy UTF-8.
pub fn urldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len()
                && bytes[index + 1].is_ascii_hexdigit()
                && bytes[index + 2].is_ascii_hexdigit() =>
            {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
                index += 2;
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nests_like_parse_str() {
        let parsed = Value::Object(parse_str("a[]=1&a[]=2&b[k]=v&b[k2][]=x&c.d=3&e[=4&f=%2B+"));
        assert_eq!(
            listify(parsed),
            json!({"a": ["1", "2"], "b": {"k": "v", "k2": ["x"]}, "c_d": "3", "e_": "4", "f": "+ "})
        );
    }

    #[test]
    fn body_wins_over_query() {
        let input = Input::new(
            "action=a&username=q",
            Some("application/x-www-form-urlencoded"),
            b"username=b",
            false,
        );
        assert_eq!(input.str("username"), Some("b"));
        assert_eq!(input.str("action"), Some("a"));

        let input = Input::new("x=1", Some("application/json"), br#"{"x": 2, "y": [1]}"#, false);
        assert_eq!(input.get("x"), Some(&json!(2)));
        assert_eq!(input.get("y.0"), Some(&json!(1)));
    }
}
