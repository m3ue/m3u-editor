//! PHP's `serialize()` and `unserialize()` for plain values (null, booleans, integers, floats,
//! strings and arrays), as the editor's cache stores arrays. A PHP array becomes a JSON list
//! when its keys are 0 to n-1 in order, else an object; integer keys become strings.

use serde_json::{Map, Number, Value};

/// `serialize($value)`.
pub fn serialize(value: &Value) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("N;"),
        Value::Bool(flag) => out.push_str(if *flag { "b:1;" } else { "b:0;" }),
        Value::Number(number) => match number.as_i64() {
            Some(int) => out.push_str(&format!("i:{int};")),
            None => out.push_str(&format!("d:{};", float(number.as_f64().unwrap_or(0.0)))),
        },
        Value::String(text) => out.push_str(&format!("s:{}:\"{text}\";", text.len())),
        Value::Array(items) => {
            out.push_str(&format!("a:{}:{{", items.len()));
            for (index, item) in items.iter().enumerate() {
                out.push_str(&format!("i:{index};"));
                write(item, out);
            }
            out.push('}');
        }
        Value::Object(map) => {
            out.push_str(&format!("a:{}:{{", map.len()));
            for (key, item) in map {
                // PHP stores a decimal integer string key as an integer
                match key.parse::<i64>() {
                    Ok(int) if int.to_string() == *key => out.push_str(&format!("i:{int};")),
                    _ => out.push_str(&format!("s:{}:\"{key}\";", key.len())),
                }
                write(item, out);
            }
            out.push('}');
        }
    }
}

/// A float as `serialize()` writes it (`serialize_precision` -1): the shortest digits that
/// round trip, in exponent form below 1e-4 or from 1e17.
fn float(value: f64) -> String {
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
    // `{:e}` is the shortest round trip: `1.2345e17`, `-3e-1`
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |rest| ("-", rest));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if !(-4..17).contains(&exponent) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { "0" } else { rest };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        return format!("{sign}{first}.{rest}E{exponent_sign}{}", exponent.abs());
    }
    let point = exponent + 1;
    let text = if point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        format!("{digits}{}", "0".repeat(point as usize - digits.len()))
    } else {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    };
    format!("{sign}{text}")
}

/// `unserialize($text)`, or `None` for an object or malformed text.
pub fn unserialize(text: &str) -> Option<Value> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    let value = reader.value()?;
    (reader.at == reader.bytes.len()).then_some(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn expect(&mut self, byte: u8) -> Option<()> {
        (self.bytes.get(self.at) == Some(&byte)).then(|| self.at += 1)
    }

    /// The text up to (not including) `end`, consumed with it.
    fn until(&mut self, end: u8) -> Option<&str> {
        let start = self.at;
        let length = self.bytes[start..].iter().position(|byte| *byte == end)?;
        self.at = start + length + 1;
        std::str::from_utf8(&self.bytes[start..start + length]).ok()
    }

    fn string(&mut self) -> Option<String> {
        let length: usize = self.until(b':')?.parse().ok()?;
        self.expect(b'"')?;
        let text = std::str::from_utf8(self.bytes.get(self.at..self.at + length)?)
            .ok()?
            .to_owned();
        self.at += length;
        self.expect(b'"')?;
        self.expect(b';')?;
        Some(text)
    }

    fn value(&mut self) -> Option<Value> {
        let kind = *self.bytes.get(self.at)?;
        self.at += 1;
        if kind == b'N' {
            self.expect(b';')?;
            return Some(Value::Null);
        }
        self.expect(b':')?;
        match kind {
            b'b' => Some(Value::Bool(self.until(b';')? == "1")),
            b'i' => Some(Value::from(self.until(b';')?.parse::<i64>().ok()?)),
            b'd' => {
                let text = self.until(b';')?;
                let float: f64 = match text {
                    "INF" => f64::INFINITY,
                    "-INF" => f64::NEG_INFINITY,
                    "NAN" => f64::NAN,
                    text => text.parse().ok()?,
                };
                Some(Number::from_f64(float).map_or(Value::Null, Value::Number))
            }
            b's' => self.string().map(Value::String),
            b'a' => {
                let count: usize = self.until(b':')?.parse().ok()?;
                self.expect(b'{')?;
                let mut entries: Vec<(Value, Value)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = self.value()?;
                    entries.push((key, self.value()?));
                }
                self.expect(b'}')?;
                let is_list = entries
                    .iter()
                    .enumerate()
                    .all(|(index, (key, _))| key.as_i64() == Some(index as i64));
                if is_list {
                    return Some(Value::Array(entries.into_iter().map(|(_, value)| value).collect()));
                }
                let mut map = Map::new();
                for (key, value) in entries {
                    let key = match key {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    map.insert(key, value);
                }
                Some(Value::Object(map))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_php_arrays() {
        let value = json!({
            "fixtures": [{"id": "1", "score": null, "winner": true, "rate": 1.5, "whole": 2.0, "name": "Café"}],
            "fresh_until": 1_796_000_000,
            "7": "seven",
        });
        let serialized = serialize(&value);
        assert_eq!(
            serialized,
            "a:3:{s:8:\"fixtures\";a:1:{i:0;a:6:{s:2:\"id\";s:1:\"1\";s:5:\"score\";N;s:6:\"winner\";b:1;s:4:\"rate\";d:1.5;s:5:\"whole\";d:2;s:4:\"name\";s:5:\"Café\";}}s:11:\"fresh_until\";i:1796000000;i:7;s:5:\"seven\";}"
        );
        let back = unserialize(&serialized).unwrap();
        assert_eq!(back["fixtures"][0]["name"], json!("Café"));
        assert_eq!(back["7"], json!("seven"));
        assert_eq!(unserialize("b:0;"), Some(json!(false)));
        assert_eq!(unserialize("a:0:{}"), Some(json!([])));
        assert_eq!(unserialize("O:8:\"stdClass\":0:{}"), None);
        let floats: Vec<String> = [
            1e15,
            1e16,
            123456789012345678.0,
            0.30000000000000004,
            0.0001,
            0.00001,
            1.5e-7,
            2.5,
        ]
        .into_iter()
        .map(float)
        .collect();
        assert_eq!(
            floats,
            [
                "1000000000000000",
                "10000000000000000",
                "1.2345678901234568E+17",
                "0.30000000000000004",
                "0.0001",
                "1.0E-5",
                "1.5E-7",
                "2.5"
            ]
        );
    }
}
