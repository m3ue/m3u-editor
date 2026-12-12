//! A request's query string as PHP parses it into `$_GET` (`parse_str()`).

use std::collections::HashMap;

use laravel::prelude::*;

/// The query's top-level keys: a string value, or `None` for an array (`key[]=...`).
#[derive(Debug, Default, Clone)]
pub struct Query(HashMap<String, Option<String>>);

impl Query {
    pub fn from_request(request: &Request) -> Self {
        Self::parse(request.uri().query().unwrap_or(""))
    }

    pub fn parse(query: &str) -> Self {
        let mut values = HashMap::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = urldecode(key);
            // PHP drops leading spaces and turns spaces and dots into underscores
            let key = key.trim_start_matches(' ');
            let (name, is_array) = match key.find('[') {
                Some(bracket) if bracket > 0 && key[bracket..].contains(']') => (&key[..bracket], true),
                _ => (key, false),
            };
            if name.is_empty() {
                continue;
            }
            let name: String = name
                .chars()
                .map(|c| if c == ' ' || c == '.' { '_' } else { c })
                .collect();
            values.insert(name, (!is_array).then(|| urldecode(value)));
        }
        Self(values)
    }

    /// `$request->get($key)` as a string (`None` when missing or an array).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.as_deref())
    }

    /// The values under a prefix (a table's, when a page has several), without it, as an
    /// object a query struct reads (`page` as a number).
    pub fn prefixed(&self, prefix: &str) -> serde_json::Value {
        let mut values = serde_json::Map::new();
        for (key, value) in &self.0 {
            let (Some(name), Some(value)) = (key.strip_prefix(prefix), value) else {
                continue;
            };
            let value = match name {
                "page" => value
                    .parse::<u64>()
                    .map_or(serde_json::Value::Null, serde_json::Value::from),
                _ => serde_json::Value::String(value.clone()),
            };
            if !value.is_null() {
                values.insert(name.to_owned(), value);
            }
        }
        serde_json::Value::Object(values)
    }

    /// `$request->has($key)`.
    pub fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
}

/// `urldecode()`: `+` as a space and `%XX` escapes (invalid ones kept), as lossy UTF-8.
fn urldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit) =>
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
    use super::Query;

    #[test]
    fn parses_like_php() {
        let query = Query::parse("username=a%20b&password=p%2Bq+r&username=c&proxy&x[]=1&a.b=2");
        assert_eq!(query.get("username"), Some("c"));
        assert_eq!(query.get("password"), Some("p+q r"));
        assert!(query.has("proxy"));
        assert_eq!(query.get("proxy"), Some(""));
        assert_eq!(query.get("x"), None);
        assert!(query.has("x"));
        assert_eq!(query.get("a_b"), Some("2"));
    }
}
