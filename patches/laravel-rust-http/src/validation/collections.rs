use std::collections::HashSet;
use std::fmt::Write;
use std::hash::Hash;

use super::Field;
use super::decoded::{Decoded, raw_strict_eq};
use super::messages::{Message, display_value};
use crate::http::input::{InputObject, InputValue};

// Cap the `:unexpected` placeholder so rejecting a large array or map doesn't
// materialize millions of unexpected keys into a single validation message.
const MAX_UNEXPECTED_BYTES: usize = 4 * 1024;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    raw_or_decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len > max).then(|| Message::rule("max_items").with("max", max.to_string())),
    )
}

pub(super) fn list(field: &Field<'_>) -> Option<Message> {
    let valid = match field.value {
        Some(value) => is_list(Some(value)),
        None => matches!(field.decoded, Decoded::List(_)),
    };
    (!valid).then(|| Message::rule("list"))
}

pub(super) fn allowed_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let failure = |unexpected: String| {
        Message::rule("allowed_keys")
            .with("values", keys.join(", "))
            .with("unexpected", unexpected)
    };
    let Some(submitted) = collection_keys(field) else {
        return Some(failure(String::new()));
    };
    let mut unexpected = String::new();
    let mut has_unexpected = false;
    match submitted {
        SubmittedKeys::Indices(len) => {
            let allowed: HashSet<usize> = keys
                .iter()
                .filter_map(|key| super::parse_list_index(key).filter(|&index| index < len))
                .collect();
            if allowed.len() == len {
                return None;
            }
            has_unexpected = true;
            for index in 0..len {
                if allowed.contains(&index) {
                    continue;
                }
                if !unexpected.is_empty() {
                    if unexpected.len() >= MAX_UNEXPECTED_BYTES {
                        break;
                    }
                    unexpected.push_str(", ");
                }
                let _ = write!(unexpected, "{index}");
            }
        }
        SubmittedKeys::Object(items) => {
            let allowed: HashSet<&str> = keys.iter().map(String::as_str).collect();
            for key in items.keys() {
                if !allowed.contains(key.as_str()) {
                    let was_empty = !has_unexpected;
                    has_unexpected = true;
                    if !push_unexpected(&mut unexpected, key, was_empty) {
                        break;
                    }
                }
            }
        }
        SubmittedKeys::DecodedMap(entries) => {
            let allowed: HashSet<&str> = keys.iter().map(String::as_str).collect();
            for (key, _, _) in entries {
                if !allowed.contains(key.as_str()) {
                    let was_empty = !has_unexpected;
                    has_unexpected = true;
                    if !push_unexpected(&mut unexpected, key, was_empty) {
                        break;
                    }
                }
            }
        }
    }
    has_unexpected.then(|| failure(unexpected))
}

pub(super) fn required_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let valid = match collection_keys(field) {
        Some(SubmittedKeys::Indices(len)) => keys
            .iter()
            .all(|key| super::parse_list_index(key).is_some_and(|index| index < len)),
        Some(SubmittedKeys::Object(items)) => keys.iter().all(|key| items.contains_key(key.as_str())),
        Some(SubmittedKeys::DecodedMap(entries)) => keys
            .iter()
            .all(|key| entries.iter().any(|(actual, _, _)| actual == key)),
        None => false,
    };
    (!valid).then(|| Message::rule("required_keys").with("values", keys.join(", ")))
}

pub(super) fn contains(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let holds_all = is_collection(field.decoded) && values.iter().all(|expected| holds(field.decoded, expected));
    (!holds_all).then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let holds_any = !is_collection(field.decoded) || values.iter().any(|expected| holds(field.decoded, expected));
    holds_any.then(|| {
        Message::rule("doesnt_contain").with(
            "values",
            values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        )
    })
}

fn is_collection(decoded: &Decoded<'_>) -> bool {
    match decoded {
        Decoded::List(_) | Decoded::Set(_) | Decoded::Map(_) => true,
        Decoded::Raw(value) => value.is_array() || value.is_object(),
        Decoded::Json(value) => value.is_array() || value.is_object(),
        _ => false,
    }
}

/// Whether a collection field holds a member equal to `expected`.
fn holds(decoded: &Decoded<'_>, expected: &InputValue) -> bool {
    use crate::http::input::InputKind;

    let json_eq = |item: &serde_json::Value| raw_strict_eq(&InputValue::from(item.clone()), expected);
    match decoded {
        Decoded::List(items) => items.iter().any(|item| item.matches_member(expected)),
        Decoded::Set(set) => set.items.iter().any(|item| item.matches_member(expected)),
        Decoded::Map(map) => map.entries.iter().any(|(_, _, item)| item.matches_member(expected)),
        Decoded::Raw(value) => match value.kind() {
            InputKind::Array(items) => items.iter().any(|item| raw_strict_eq(item, expected)),
            InputKind::Object(map) => map.values().any(|item| raw_strict_eq(item, expected)),
            _ => false,
        },
        Decoded::Json(value) => match value.as_ref() {
            serde_json::Value::Array(items) => items.iter().any(json_eq),
            serde_json::Value::Object(map) => map.values().any(json_eq),
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn distinct(field: &Field<'_>) -> Option<Message> {
    use crate::http::input::InputKind;

    let duplicated = match field.decoded {
        Decoded::Set(set) => set.len < raw_item_count(field.value).unwrap_or(set.len),
        Decoded::List(items) => has_duplicate(items.iter()),
        Decoded::Map(map) => has_duplicate(map.entries.iter().map(|(_, _, value)| value)),
        Decoded::Raw(value) => match value.kind() {
            InputKind::Array(items) => has_duplicate(items.iter().map(Decoded::Raw)),
            InputKind::Object(map) => has_duplicate(map.values().map(Decoded::Raw)),
            _ => return Some(Message::rule("array")),
        },
        Decoded::Json(value) => match value.as_ref() {
            serde_json::Value::Array(items) => has_duplicate(items.iter().cloned().map(|v| Decoded::Json(Box::new(v)))),
            serde_json::Value::Object(map) => has_duplicate(map.values().cloned().map(|v| Decoded::Json(Box::new(v)))),
            _ => return Some(Message::rule("array")),
        },
        _ => return Some(Message::rule("array")),
    };
    duplicated.then(|| Message::rule("distinct"))
}

fn has_duplicate<T: Eq + Hash>(items: impl ExactSizeIterator<Item = T>) -> bool {
    let mut seen = HashSet::with_capacity(items.len());
    items.into_iter().any(|item| !seen.insert(item))
}

fn is_list(value: Option<&InputValue>) -> bool {
    use crate::http::input::InputKind;

    match value.map(InputValue::kind) {
        Some(InputKind::Array(_)) => true,
        Some(InputKind::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

pub(super) fn raw_item_count(value: Option<&InputValue>) -> Option<usize> {
    use crate::http::input::InputKind;

    match value.map(InputValue::kind) {
        Some(InputKind::Array(items)) => Some(items.len()),
        Some(InputKind::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn decoded_item_count(field: &Field<'_>) -> Option<usize> {
    use crate::http::input::InputKind;

    match field.decoded {
        Decoded::List(items) => Some(items.len()),
        Decoded::Set(set) => Some(set.len),
        Decoded::Map(map) => Some(map.len),
        Decoded::Raw(value) => match value.kind() {
            InputKind::Array(items) => Some(items.len()),
            InputKind::Object(items) => Some(items.len()),
            _ => None,
        },
        Decoded::Json(value) => match value.as_ref() {
            serde_json::Value::Array(items) => Some(items.len()),
            serde_json::Value::Object(items) => Some(items.len()),
            _ => None,
        },
        _ => None,
    }
}

fn raw_or_decoded_item_count(field: &Field<'_>) -> Option<usize> {
    if field.value.is_some() {
        raw_item_count(field.value)
    } else {
        decoded_item_count(field)
    }
}

enum SubmittedKeys<'a> {
    Indices(usize),
    Object(&'a InputObject),
    DecodedMap(&'a [(String, Decoded<'a>, Decoded<'a>)]),
}

fn collection_keys<'a>(field: &'a Field<'a>) -> Option<SubmittedKeys<'a>> {
    use crate::http::input::InputKind;

    if let Some(value) = field.value {
        return match value.kind() {
            InputKind::Array(items) => Some(SubmittedKeys::Indices(items.len())),
            InputKind::Object(items) => Some(SubmittedKeys::Object(items)),
            _ => None,
        };
    }
    match field.decoded {
        Decoded::List(items) => Some(SubmittedKeys::Indices(items.len())),
        Decoded::Set(set) => Some(SubmittedKeys::Indices(set.len)),
        Decoded::Map(map) => Some(SubmittedKeys::DecodedMap(&map.entries)),
        _ => None,
    }
}

fn push_unexpected(unexpected: &mut String, key: &str, first: bool) -> bool {
    if first {
        if key.len() <= MAX_UNEXPECTED_BYTES {
            unexpected.push_str(key);
            return true;
        }
        let end = key.floor_char_boundary(MAX_UNEXPECTED_BYTES);
        unexpected.push_str(&key[..end]);
        return false;
    }
    if unexpected.len().saturating_add(2).saturating_add(key.len()) > MAX_UNEXPECTED_BYTES {
        return false;
    }
    unexpected.push_str(", ");
    unexpected.push_str(key);
    true
}
