use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::hash::Hash;

use super::decoded::{Decoded, DecodedRef, raw_strict_eq};
use super::invalid_input::MAX_FAILED_FIELDS;
use super::messages::{Message, Presentation, display_value};
use super::{Field, blank, child_path};
use crate::http::input::{InputObject, InputValue};

// A large array or map could otherwise put millions of keys in one `:unexpected` placeholder...
const MAX_UNEXPECTED_BYTES: usize = 4 * 1024;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    let count = match field.value {
        Some(value) => raw_item_count(value),
        None => decoded_item_count(field),
    };
    count.map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len > max).then(|| Message::rule("max_items").with("max", max.to_string())),
    )
}

pub(super) fn list(field: &Field<'_>) -> Option<Message> {
    let valid = match field.value {
        Some(value) => is_list(value),
        None => matches!(field.decoded, Decoded::List(_)),
    };
    (!valid).then(|| Message::rule("list"))
}

pub(super) fn allowed_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let unexpected = match collection_keys(field) {
        None => String::new(),
        Some(SubmittedKeys::Object(items)) => unexpected_keys(items.keys(), keys)?,
        Some(SubmittedKeys::DecodedMap(entries)) => unexpected_keys(entries.iter().map(|(key, _, _)| key), keys)?,
        Some(SubmittedKeys::Indices(len)) => {
            let allowed: HashSet<usize> = keys
                .iter()
                .filter_map(|key| super::parse_list_index(key).filter(|&index| index < len))
                .collect();
            if allowed.len() == len {
                return None;
            }

            let mut unexpected = String::new();
            for index in 0..len {
                if allowed.contains(&index) {
                    continue;
                }
                if unexpected.len() >= MAX_UNEXPECTED_BYTES {
                    break;
                }
                if !unexpected.is_empty() {
                    unexpected.push_str(", ");
                }
                let _ = write!(unexpected, "{index}");
            }
            unexpected
        }
    };

    Some(
        Message::rule("allowed_keys")
            .with("values", keys.join(", "))
            .with("unexpected", unexpected),
    )
}

fn unexpected_keys<'a>(submitted: impl Iterator<Item = &'a String>, keys: &[String]) -> Option<String> {
    let allowed: HashSet<_> = keys.iter().collect();
    let mut unexpected = submitted.filter(|key| !allowed.contains(*key));
    let first = unexpected.next()?;
    if first.len() > MAX_UNEXPECTED_BYTES {
        return Some(first[..first.floor_char_boundary(MAX_UNEXPECTED_BYTES)].to_owned());
    }

    let mut text = first.clone();
    for key in unexpected {
        if text.len() + 2 + key.len() > MAX_UNEXPECTED_BYTES {
            break;
        }
        text.push_str(", ");
        text.push_str(key);
    }
    Some(text)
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
    let valid = decoded_item_count(field).is_some() && values.iter().all(|expected| holds(field.decoded, expected));
    (!valid).then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let valid = decoded_item_count(field).is_some() && values.iter().all(|expected| !holds(field.decoded, expected));
    (!valid).then(|| {
        Message::rule("doesnt_contain").with(
            "values",
            values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        )
    })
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
        Decoded::Set(set) => field
            .value
            .and_then(raw_item_count)
            .is_some_and(|count| count > set.len),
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

/// The path and message of every item field at `path` whose value another item repeats.
pub(super) fn distinct_by(field: &Field<'_>, path: &str) -> Vec<(String, String)> {
    let Some(entries) = super::collection_entries(field.decoded, field.value) else {
        return vec![(field.name.to_owned(), field.message(&Message::rule("array")))];
    };

    let mut item_rules = None;
    let mut values = Vec::with_capacity(entries.len());
    for (key, item, raw) in &entries {
        let Some(raw) = raw else { continue };
        let found = match item {
            Some(item @ Decoded::Struct(item_struct)) => {
                let rules = item_rules.get_or_insert_with(|| (item_struct.rules)());
                raw.as_object()
                    .and_then(|object| rules.resolve_submitted(object, path))
                    .zip(item.get_path(path, rules))
                    .map(|((submitted, _), (value, _, _))| (submitted, DecodedRef::Borrowed(value)))
            }
            Some(Decoded::Raw(_)) | None => crate::http::input::descend_input(raw, path.split('.'))
                .map(|value| (path.to_owned(), DecodedRef::Owned(Decoded::Raw(value)))),
            Some(_) => None,
        };
        let Some((submitted, value)) = found else { continue };
        if value.is_missing() || value.is_null() || value.as_str().is_some_and(blank) {
            continue;
        }

        // A field that failed to decode holds a placeholder, which could match another item's value...
        let item_name = child_path(field.name, key);
        if field.failed_within(&item_name, &submitted) || field.failed_within(&item_name, path) {
            continue;
        }
        values.push((child_path(&item_name, &submitted), value));
    }

    let mut counts: HashMap<&Decoded<'_>, usize> = HashMap::with_capacity(values.len());
    for (_, value) in &values {
        *counts.entry(&**value).or_default() += 1;
    }

    let mut presentation = None;
    values
        .iter()
        .filter(|(_, value)| counts[&**value] > 1)
        .take(MAX_FAILED_FIELDS)
        .map(|(name, _)| {
            let presentation = presentation.get_or_insert_with(|| Presentation {
                label: field.label_of(name),
                invalid: None,
            });
            let message = Message::rule("distinct").render(name, presentation, field.message_override);
            (name.clone(), message)
        })
        .collect()
}

fn has_duplicate<T: Eq + Hash>(items: impl ExactSizeIterator<Item = T>) -> bool {
    let mut seen = HashSet::with_capacity(items.len());
    items.into_iter().any(|item| !seen.insert(item))
}

fn is_list(value: &InputValue) -> bool {
    use crate::http::input::InputKind;

    match value.kind() {
        InputKind::Array(_) => true,
        InputKind::Object(items) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

pub(super) fn raw_item_count(value: &InputValue) -> Option<usize> {
    use crate::http::input::InputKind;

    match value.kind() {
        InputKind::Array(items) => Some(items.len()),
        InputKind::Object(items) => Some(items.len()),
        _ => None,
    }
}

fn decoded_item_count(field: &Field<'_>) -> Option<usize> {
    match field.decoded {
        Decoded::List(items) => Some(items.len()),
        Decoded::Set(set) => Some(set.len),
        Decoded::Map(map) => Some(map.len),
        Decoded::Raw(value) => raw_item_count(value),
        Decoded::Json(value) => match value.as_ref() {
            serde_json::Value::Array(items) => Some(items.len()),
            serde_json::Value::Object(items) => Some(items.len()),
            _ => None,
        },
        _ => None,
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
