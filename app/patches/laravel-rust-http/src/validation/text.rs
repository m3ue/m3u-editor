use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Deserialize;

use super::Field;
use super::decoded::Decoded;
use super::messages::{Message, float_text};
use crate::http::input::InputValue;

static ALPHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\pL\pM]+\z").expect("valid letter pattern"));
static ALPHA_NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN]+\z").expect("valid alphanumeric pattern"));
static ALPHA_DASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN_-]+\z").expect("valid identifier pattern"));

pub(super) fn min_length(field: &Field<'_>, min: usize) -> Option<Message> {
    field.decoded.text_representation().map_or_else(
        || Some(Message::rule("string").implied_by_type()),
        |text| (text.chars().count() < min).then(|| Message::rule("min_length").with("min", min.to_string())),
    )
}

pub(super) fn max_length(field: &Field<'_>, max: usize) -> Option<Message> {
    field.decoded.text_representation().map_or_else(
        || Some(Message::rule("string").implied_by_type()),
        |text| (text.chars().count() > max).then(|| Message::rule("max_length").with("max", max.to_string())),
    )
}

pub(super) fn string(field: &Field<'_>, rule: &'static str, valid: impl FnOnce(&str) -> bool) -> Option<Message> {
    (!field.decoded.text_representation().as_deref().is_some_and(valid)).then(|| Message::rule(rule))
}

pub(super) fn string_or_number(
    field: &Field<'_>,
    rule: &'static str,
    valid: impl FnOnce(&str) -> bool,
) -> Option<Message> {
    (!field.decoded.numeric_or_text().as_deref().is_some_and(valid)).then(|| Message::rule(rule))
}

pub(super) fn string_type(field: &Field<'_>) -> Option<Message> {
    if let Some(raw) = field.value {
        return (!raw.is_null() && !raw.is_string()).then(|| Message::rule("string"));
    }
    (!field.decoded.is_missing() && !field.decoded.is_null() && !field.decoded.is_string_like())
        .then(|| Message::rule("string"))
}

pub(super) fn password(field: &Field<'_>) -> Option<Message> {
    let max = crate::hash::MAX_PASSWORD_BYTES;
    field
        .decoded
        .as_str()
        .is_some_and(|password| password.len() > max)
        .then(|| Message::rule("max_bytes").with("max", max.to_string()))
}

pub(super) fn json(field: &Field<'_>) -> Option<Message> {
    let text = match field.decoded {
        Decoded::Raw(raw) => raw_scalar_text(raw),
        Decoded::Json(value) => match value {
            serde_json::Value::String(text) => Some(Cow::Borrowed(text.as_str())),
            serde_json::Value::Number(number) => Some(Cow::Owned(if number.is_f64() {
                float_text(number.as_f64()?)
            } else {
                number.to_string()
            })),
            serde_json::Value::Bool(true) => Some(Cow::Borrowed("1")),
            serde_json::Value::Bool(false) | serde_json::Value::Null => Some(Cow::Borrowed("")),
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
        },
        other => other.numeric_or_text().or(match other {
            Decoded::Bool(true) => Some(Cow::Borrowed("1")),
            Decoded::Bool(false) | Decoded::Null => Some(Cow::Borrowed("")),
            _ => None,
        }),
    };
    (!text.as_deref().is_some_and(valid_json)).then(|| Message::rule("json"))
}

pub(super) fn digits(field: &Field<'_>, count: usize) -> Option<Message> {
    (digit_count(field) != Some(count)).then(|| Message::rule("digits").with("digits", count.to_string()))
}

pub(super) fn digits_between(field: &Field<'_>, min: usize, max: usize) -> Option<Message> {
    (!digit_count(field).is_some_and(|n| (min..=max).contains(&n))).then(|| {
        Message::rule("digits_between")
            .with("min", min.to_string())
            .with("max", max.to_string())
    })
}

pub(super) fn min_digits(field: &Field<'_>, min: usize) -> Option<Message> {
    digit_count(field)
        .is_none_or(|n| n < min)
        .then(|| Message::rule("min_digits").with("min", min.to_string()))
}

pub(super) fn max_digits(field: &Field<'_>, max: usize) -> Option<Message> {
    digit_count(field)
        .is_none_or(|n| n > max)
        .then(|| Message::rule("max_digits").with("max", max.to_string()))
}

pub(super) fn one_of(field: &Field<'_>, values: &[String]) -> Option<Message> {
    (!choice(field, values)).then(|| Message::rule("one_of").with("values", values.join(", ")))
}

pub(super) fn not_one_of(field: &Field<'_>, values: &[String]) -> Option<Message> {
    choice(field, values).then(|| Message::rule("not_one_of").with("values", values.join(", ")))
}

pub(super) fn prefix(field: &Field<'_>, rule: &'static str, values: &[String], expected: bool) -> Option<Message> {
    affix(field, rule, values, expected, |text, value| text.starts_with(value))
}

pub(super) fn suffix(field: &Field<'_>, rule: &'static str, values: &[String], expected: bool) -> Option<Message> {
    affix(field, rule, values, expected, |text, value| text.ends_with(value))
}

fn affix(
    field: &Field<'_>,
    rule: &'static str,
    values: &[String],
    expected: bool,
    matches: fn(&str, &str) -> bool,
) -> Option<Message> {
    let valid = field
        .decoded
        .numeric_or_text()
        .as_deref()
        .is_some_and(|text| values.iter().filter(|v| !v.is_empty()).any(|v| matches(text, v)) == expected);
    (!valid).then(|| Message::rule(rule).with("values", values.join(", ")))
}

pub(super) fn same(field: &Field<'_>, other: &str) -> Option<Message> {
    (!same_as_other(field, other)).then(|| Message::rule("same").with("other", field.other_label(other)))
}

pub(super) fn different(field: &Field<'_>, other: &str) -> Option<Message> {
    if !field.other_is_present(other) {
        return None;
    }
    same_as_other(field, other).then(|| Message::rule("different").with("other", field.other_label(other)))
}

fn same_as_other(field: &Field<'_>, other: &str) -> bool {
    let left = if field.is_present() {
        field.decoded
    } else {
        &Decoded::Null
    };
    let right_ref = field.other_is_present(other).then(|| field.other_decoded(other));
    let right: &Decoded<'_> = right_ref.as_deref().unwrap_or(&Decoded::Null);
    left == right
}

pub(super) fn confirmed(field: &Field<'_>) -> Option<Message> {
    if !field.is_present() {
        return Some(Message::rule("confirmed"));
    }
    let Some(confirmation) = field.confirmation() else {
        if field.decoded.is_null() {
            return None;
        }
        return Some(Message::rule("confirmed"));
    };
    if let Some(confirm_ops) = field.confirm {
        let (matched, passwords) = confirm_ops.confirm(confirmation);
        if let Some(request) = field.request
            && !passwords.is_empty()
            && let Some(confirm_path) = field.confirmation_segments()
        {
            let prefixed: Vec<Vec<String>> = passwords
                .into_iter()
                .map(|mut tail| {
                    let mut full = confirm_path.clone();
                    full.append(&mut tail);
                    full
                })
                .collect();
            request.hide_passwords(prefixed);
        }
        return (!matched).then(|| Message::rule("confirmed"));
    }
    let matched = field.decoded.matches_confirmation(confirmation);
    (!matched).then(|| Message::rule("confirmed"))
}

pub(super) fn hex_color(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.strip_prefix('#')
        .is_some_and(|s| matches!(s.len(), 3 | 4 | 6 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn ulid(text: &str) -> bool {
    // The parser truncates excess high bits, so check that the ULID fits 128 bits...
    text.len() == 26 && matches!(text.as_bytes()[0], b'0'..=b'7') && ulid::Ulid::from_string(text).is_ok()
}

pub(super) fn base64(text: &str) -> bool {
    !text.is_empty() && STANDARD.decode(text).is_ok_and(|bytes| STANDARD.encode(bytes) == text)
}

pub(super) fn alpha(text: &str) -> bool {
    ALPHA.is_match(text)
}

pub(super) fn alpha_num(text: &str) -> bool {
    ALPHA_NUM.is_match(text)
}

pub(super) fn alpha_dash(text: &str) -> bool {
    ALPHA_DASH.is_match(text)
}

pub(super) fn lowercase(text: &str) -> bool {
    text.to_lowercase() == text
}

pub(super) fn uppercase(text: &str) -> bool {
    text.to_uppercase() == text
}

pub(super) fn ip(text: &str) -> bool {
    text.parse::<IpAddr>().is_ok()
}

pub(super) fn ipv4(text: &str) -> bool {
    text.parse::<Ipv4Addr>().is_ok()
}

pub(super) fn ipv6(text: &str) -> bool {
    text.parse::<Ipv6Addr>().is_ok()
}

fn digit_count(field: &Field<'_>) -> Option<usize> {
    field
        .decoded
        .numeric_or_text()
        .as_deref()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::len)
}

fn choice(field: &Field<'_>, values: &[String]) -> bool {
    field.is_present() && values.iter().any(|expected| field.decoded.matches_choice(expected))
}

pub(super) fn raw_scalar_text(value: &InputValue) -> Option<Cow<'_, str>> {
    match value {
        InputValue::String(s) => Some(Cow::Borrowed(s)),
        InputValue::Number(n) => Some(Cow::Owned(if n.is_f64() {
            float_text(n.as_f64()?)
        } else {
            n.to_string()
        })),
        InputValue::Bool(b) => Some(Cow::Borrowed(if *b { "1" } else { "" })),
        InputValue::Null => Some(Cow::Borrowed("")),
        _ => None,
    }
}

fn valid_json(s: &str) -> bool {
    let mut decoder = serde_json::Deserializer::from_str(s);
    if serde::de::IgnoredAny::deserialize(&mut decoder).is_err() || decoder.end().is_err() {
        return false;
    }
    // Syntax-only decoding permits numbers beyond f64's range, so also check escaped strings and depth below 512...
    let mut depth = 0_usize;
    let mut string_start = None;
    let mut escaped = false;
    let mut has_escape = false;
    for (index, byte) in s.bytes().enumerate() {
        if let Some(start) = string_start {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
                has_escape = true;
            } else if byte == b'"' {
                if has_escape && serde_json::from_str::<String>(&s[start..=index]).is_err() {
                    return false;
                }
                string_start = None;
            }
        } else {
            match byte {
                b'"' => {
                    string_start = Some(index);
                    has_escape = false;
                }
                b'[' | b'{' => {
                    depth += 1;
                    if depth >= 512 {
                        return false;
                    }
                }
                b']' | b'}' => depth -= 1,
                _ => {}
            }
        }
    }
    true
}

pub(super) fn valid_uuid(s: &str, version: Option<u8>) -> bool {
    s.len() == 36
        && uuid::Uuid::try_parse(s).is_ok_and(|uuid| match version {
            None => true,
            Some(0) => uuid.is_nil(),
            Some(version) => {
                (1..=8).contains(&version)
                    && uuid.get_variant() == uuid::Variant::RFC4122
                    && uuid.get_version_num() == usize::from(version)
            }
        })
}

pub(super) fn mac_address(s: &str) -> bool {
    let (width, separator) = match s.len() {
        17 if matches!(s.as_bytes()[2], b':' | b'-') => (3, s.as_bytes()[2]),
        14 if s.as_bytes()[4] == b'.' => (5, b'.'),
        _ => return false,
    };
    s.bytes().enumerate().all(|(i, b)| {
        if i % width == width - 1 {
            b == separator
        } else {
            b.is_ascii_hexdigit()
        }
    })
}
