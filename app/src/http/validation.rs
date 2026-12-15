//! Request validation: the controllers' `$request->validate([...])` rules, as Laravel's
//! validator reads them, answered as its `ValidationException` renders. A passing input comes back with
//! each value as its rules read it (an `integer` field's `"5"` as `5`, a `boolean` field's
//! `"1"` as `true`), so the handlers read typed JSON whether the request sent JSON, a form or
//! a query string.

use laravel::db::{self, col};
use laravel::prelude::*;
use serde_json::{Map, Number, Value, json};

use crate::http::response::{expects_json, php_json, redirect};

/// A field's rules: a path (`ids.*` for each item of a list) and its rules, `|`-separated as
/// the controller writes them. `exists:{table}` is `Rule::exists($table, 'id')` scoped to the
/// caller's `user_id`.
pub(crate) type Rules<'a> = &'a [(&'a str, &'a str)];

/// The failed fields' messages, in rule order, as Laravel's `MessageBag`.
#[derive(Default)]
pub(crate) struct Errors(Vec<(String, Vec<String>)>);

impl Errors {
    fn add(&mut self, field: &str, message: String) {
        match self.0.iter_mut().find(|(name, _)| name == field) {
            Some((_, messages)) => messages.push(message),
            None => self.0.push((field.to_owned(), vec![message])),
        }
    }

    fn has(&self, field: &str) -> bool {
        self.0.iter().any(|(name, _)| name == field)
    }

    /// The failed validation as Laravel renders it: the 422 JSON for a request that wants JSON,
    /// else `redirect()->back()`, to the `Referer` or the root URL (these routes have no session).
    pub(crate) fn response(self, request: &Request) -> Response {
        if expects_json(request) {
            return self.json();
        }
        let back = request
            .header("referer")
            .filter(|referer| !referer.is_empty())
            .map_or_else(|| crate::http::root_url(request), str::to_owned);
        redirect(&back, None)
    }

    /// `ValidationException::summarize()` with the errors, as a 422.
    fn json(self) -> Response {
        let count: usize = self.0.iter().map(|(_, messages)| messages.len()).sum();
        let first = self
            .0
            .first()
            .and_then(|(_, messages)| messages.first())
            .cloned()
            .unwrap_or_default();
        let message = match count {
            0 | 1 => first,
            2 => format!("{first} (and 1 more error)"),
            more => format!("{first} (and {} more errors)", more - 1),
        };
        let errors: Map<String, Value> = self
            .0
            .into_iter()
            .map(|(field, messages)| (field, json!(messages)))
            .collect();
        php_json(422, &json!({ "message": message, "errors": errors }))
    }
}

/// Validates `input` for the caller: `Ok` with the input as its rules read it, or `Err` with
/// the failures.
pub(crate) async fn check(
    input: &Map<String, Value>,
    rules: Rules<'_>,
    user_id: i64,
) -> laravel::Result<Result<Map<String, Value>, Errors>> {
    let mut errors = Errors::default();
    let mut normalized = Value::Object(input.clone());
    for (pattern, rule_text) in rules {
        let rules: Vec<&str> = rule_text.split('|').collect();
        for attribute in expand(&Value::Object(input.clone()), pattern) {
            let value = lookup(&Value::Object(input.clone()), &attribute).cloned();
            if let Some(value) =
                validate_attribute(&attribute, pattern, value.as_ref(), &rules, input, user_id, &mut errors).await?
                && !errors.has(&attribute)
            {
                set(&mut normalized, &attribute, value);
            }
        }
    }
    if errors.0.is_empty() {
        Ok(Ok(match normalized {
            Value::Object(map) => map,
            _ => Map::new(),
        }))
    } else {
        Ok(Err(errors))
    }
}

/// The concrete paths a pattern names: each `*` over the items (or keys) the input has there.
fn expand(input: &Value, pattern: &str) -> Vec<String> {
    let mut paths = vec![String::new()];
    for segment in pattern.split('.') {
        let mut next = Vec::new();
        for path in paths {
            if segment == "*" {
                match lookup(input, &path) {
                    Some(Value::Array(items)) => {
                        next.extend((0..items.len()).map(|index| join(&path, &index.to_string())))
                    }
                    Some(Value::Object(map)) => next.extend(map.keys().map(|key| join(&path, key))),
                    _ => {}
                }
            } else {
                next.push(join(&path, segment));
            }
        }
        paths = next;
    }
    paths
}

fn join(path: &str, segment: &str) -> String {
    if path.is_empty() {
        segment.to_owned()
    } else {
        format!("{path}.{segment}")
    }
}

/// The value at a dotted path, when the input has one.
fn lookup<'a>(input: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(input);
    }
    let mut value = input;
    for part in path.split('.') {
        value = match value {
            Value::Object(map) => map.get(part)?,
            Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

/// Replaces the value at a dotted path that exists.
fn set(input: &mut Value, path: &str, replacement: Value) {
    let mut value = input;
    for part in path.split('.') {
        value = match value {
            Value::Object(map) => match map.get_mut(part) {
                Some(next) => next,
                None => return,
            },
            Value::Array(items) => match part.parse::<usize>().ok().and_then(|index| items.get_mut(index)) {
                Some(next) => next,
                None => return,
            },
            _ => return,
        };
    }
    *value = replacement;
}

/// `getDisplayableAttribute()`: the path with spaces for underscores, or as it is for an item
/// of a wildcard rule (an implicit attribute).
fn label(attribute: &str, pattern: &str) -> String {
    if pattern.contains('*') {
        attribute.to_owned()
    } else {
        attribute.replace('_', " ")
    }
}

/// Laravel's `required`: present and not null, blank text or an empty list.
fn filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

/// `filter_var($value, FILTER_VALIDATE_INT)`: the integer it reads, when it reads one.
fn as_integer(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|float| float.fract() == 0.0 && float.abs() < 9.2e18)
                .map(|float| float as i64)
        }),
        Value::String(text) => integer(text.trim()),
        Value::Bool(true) => Some(1),
        _ => None,
    }
}

/// `is_numeric()`: the number it reads, when it reads one.
pub(crate) fn as_number(value: &Value) -> Option<Number> {
    match value {
        Value::Number(number) => Some(number.clone()),
        Value::String(text) => {
            let trimmed = text
                .trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
                .trim_end();
            let plain = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            let digits = plain.split(['e', 'E']).next().unwrap_or_default();
            if plain.is_empty() || !digits.bytes().any(|byte| byte.is_ascii_digit()) {
                return None;
            }
            match trimmed.parse::<i64>() {
                Ok(integer) => Some(Number::from(integer)),
                Err(_) => trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|float| float.is_finite())
                    .and_then(Number::from_f64),
            }
        }
        _ => None,
    }
}

/// Laravel's `boolean`: the bool it reads, when it reads one.
fn as_boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        Value::String(text) => match text.as_str() {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

/// Text as `in` and `distinct` compare it (`(string)` of a scalar).
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(true) => Some("1".into()),
        Value::Bool(false) => Some(String::new()),
        _ => None,
    }
}

/// Checks one attribute, adding its messages, and returns the value as its rules read it.
#[allow(clippy::too_many_arguments)]
async fn validate_attribute(
    attribute: &str,
    pattern: &str,
    value: Option<&Value>,
    rules: &[&str],
    input: &Map<String, Value>,
    user_id: i64,
    errors: &mut Errors,
) -> laravel::Result<Option<Value>> {
    if rules.contains(&"sometimes") && value.is_none() {
        return Ok(None);
    }
    let nullable = rules.contains(&"nullable");
    let numeric = rules.iter().any(|rule| matches!(*rule, "integer" | "numeric"));
    let name = label(attribute, pattern);
    let mut read = value.cloned();
    let mut integer_failed = false;
    for rule in rules {
        let (rule, argument) = rule.split_once(':').unwrap_or((rule, ""));
        let implicit = matches!(
            rule,
            "required" | "required_without" | "required_if" | "required_unless"
        );
        if !implicit {
            // Non-implicit rules skip a missing field, blank text and a nullable field's null
            match value {
                None => continue,
                Some(Value::String(text)) if text.trim().is_empty() => continue,
                Some(Value::Null) if nullable => continue,
                _ => {}
            }
        }
        let value_ref = value.unwrap_or(&Value::Null);
        let failure = match rule {
            "sometimes" | "nullable" => None,
            "required" => (!filled(value)).then(|| format!("The {name} field is required.")),
            "required_without" => {
                let others: Vec<&str> = argument.split(',').collect();
                let missing = others.iter().any(|other| !filled(input.get(*other)));
                (missing && !filled(value)).then(|| {
                    format!(
                        "The {name} field is required when {} is not present.",
                        others
                            .iter()
                            .map(|other| label(other, other))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    )
                })
            }
            // `type,series`: required while the other field is (or, for `required_unless`, isn't)
            // one of the values
            "required_if" | "required_unless" => {
                let (other, values) = argument.split_once(',').unwrap_or((argument, ""));
                let values: Vec<&str> = values.split(',').collect();
                let matched = input
                    .get(other)
                    .and_then(scalar_text)
                    .is_some_and(|text| values.contains(&text.as_str()));
                let applies = if rule == "required_if" { matched } else { !matched };
                (applies && !filled(value)).then(|| {
                    if rule == "required_if" {
                        format!(
                            "The {name} field is required when {} is {}.",
                            label(other, other),
                            values.join(", ")
                        )
                    } else {
                        format!(
                            "The {name} field is required unless {} is in {}.",
                            label(other, other),
                            values.join(", ")
                        )
                    }
                })
            }
            "string" => (!value_ref.is_string()).then(|| format!("The {name} field must be a string.")),
            "integer" => match as_integer(value_ref) {
                Some(number) => {
                    read = Some(json!(number));
                    None
                }
                None => {
                    integer_failed = true;
                    Some(format!("The {name} field must be an integer."))
                }
            },
            // A numeric string stays as sent, as the editor binds it
            "numeric" => as_number(value_ref)
                .is_none()
                .then(|| format!("The {name} field must be a number.")),
            "boolean" => match as_boolean(value_ref) {
                Some(flag) => {
                    read = Some(json!(flag));
                    None
                }
                None => Some(format!("The {name} field must be true or false.")),
            },
            "array" => (!(value_ref.is_array() || value_ref.is_object()))
                .then(|| format!("The {name} field must be an array.")),
            "url" => {
                let valid = value_ref.as_str().is_some_and(is_url);
                (!valid).then(|| format!("The {name} field must be a valid URL."))
            }
            "in" => {
                let valid = scalar_text(value_ref).is_some_and(|text| argument.split(',').any(|choice| choice == text));
                (!valid).then(|| format!("The selected {name} is invalid."))
            }
            // `preg_match()` of the delimited pattern, on text or a number
            "regex" => {
                let text = match value_ref {
                    Value::String(text) => Some(text.clone()),
                    Value::Number(number) => Some(number.to_string()),
                    _ => None,
                };
                let matches = text.is_some_and(|text| {
                    crate::support::pcre::Pattern::compile(argument).is_ok_and(|pattern| pattern.is_match(&text))
                });
                (!matches).then(|| format!("The {name} field format is invalid."))
            }
            "min" | "max" => size_failure(rule, argument, value_ref, numeric, &name),
            // `collect($value)->duplicates()` on a list (the bulk failovers' own closure)
            "distinct_items" => {
                let items: Vec<&Value> = match value_ref {
                    Value::Array(items) => items.iter().collect(),
                    Value::Object(items) => items.values().collect(),
                    _ => Vec::new(),
                };
                let repeated = items.iter().enumerate().any(|(index, item)| {
                    items[..index]
                        .iter()
                        .any(|earlier| crate::support::json::loose_eq(earlier, item))
                });
                repeated.then(|| format!("The {name} field has a duplicate value."))
            }
            "distinct" => {
                let siblings = siblings(input, pattern, attribute);
                let mine = scalar_text(value_ref);
                let repeated = mine.is_some() && siblings.iter().filter(|other| scalar_text(other) == mine).count() > 1;
                repeated.then(|| format!("The {name} field has a duplicate value."))
            }
            "exists" => {
                // An id the `integer` rule refused would be a database error in the editor
                if integer_failed {
                    None
                } else {
                    let found = match as_integer(value_ref) {
                        Some(id) => {
                            db::table(argument)
                                .filter(col("id").eq(id) & col("user_id").eq(user_id))
                                .count()
                                .await?
                                > 0
                        }
                        None => false,
                    };
                    (!found).then(|| format!("The selected {name} is invalid."))
                }
            }
            other => unreachable!("no `{other}` rule"),
        };
        if let Some(message) = failure {
            errors.add(attribute, message);
            // A failed `required` stops the field's other rules
            if implicit {
                break;
            }
        }
    }
    Ok(read)
}

/// `min` and `max`: a number's value (with a numeric rule), a list's items, else text's
/// characters.
fn size_failure(rule: &str, argument: &str, value: &Value, numeric: bool, name: &str) -> Option<String> {
    let limit: f64 = argument.parse().ok()?;
    let (size, kind) = match value {
        Value::Array(items) => (items.len() as f64, "array"),
        Value::Object(map) => (map.len() as f64, "array"),
        _ if numeric => (as_number(value).and_then(|number| number.as_f64())?, "numeric"),
        Value::Number(number) => (number.as_f64()?, "numeric"),
        Value::String(text) => (text.chars().count() as f64, "string"),
        _ => return None,
    };
    let fails = if rule == "min" { size < limit } else { size > limit };
    if !fails {
        return None;
    }
    Some(match (rule, kind) {
        ("min", "numeric") => format!("The {name} field must be at least {argument}."),
        ("min", "array") => format!("The {name} field must have at least {argument} items."),
        ("min", _) => format!("The {name} field must be at least {argument} characters."),
        (_, "numeric") => format!("The {name} field must not be greater than {argument}."),
        (_, "array") => format!("The {name} field must not have more than {argument} items."),
        _ => format!("The {name} field must not be greater than {argument} characters."),
    })
}

/// The values beside an item that a `distinct` pattern names (`ids.*`: every item of `ids`).
fn siblings(input: &Map<String, Value>, pattern: &str, attribute: &str) -> Vec<Value> {
    let root = Value::Object(input.clone());
    // Each `*` but the last stays the attribute's own index
    let attribute_parts: Vec<&str> = attribute.split('.').collect();
    let pattern_parts: Vec<&str> = pattern.split('.').collect();
    let last_star = pattern_parts.iter().rposition(|part| *part == "*");
    let concrete: Vec<String> = pattern_parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if *part == "*" && Some(index) != last_star {
                attribute_parts.get(index).copied().unwrap_or(part).to_owned()
            } else {
                (*part).to_owned()
            }
        })
        .collect();
    expand(&root, &concrete.join("."))
        .iter()
        .filter_map(|path| lookup(&root, path).cloned())
        .collect()
}

/// Laravel's `url` rule (`Str::isUrl()`): a URL with a scheme Laravel knows and a host.
fn is_url(text: &str) -> bool {
    let scheme = text.split_once("://").map(|(scheme, _)| scheme.to_ascii_lowercase());
    let known = scheme.as_deref().is_some_and(|scheme| {
        matches!(
            scheme,
            "http" | "https" | "ftp" | "ftps" | "rtmp" | "rtsp" | "udp" | "rtp" | "mms" | "mmsh"
        )
    });
    known && crate::support::php_url::is_valid(text)
}

/// The `integer` rule (`FILTER_VALIDATE_INT`) and the value's `(int)` cast.
pub(crate) fn integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    text.trim_start_matches('+').parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_list_patterns_over_the_items() {
        let input = json!({ "ids": [1, 2], "mappings": [{ "primary_channel_id": 1 }, {}] });
        assert_eq!(expand(&input, "ids.*"), ["ids.0", "ids.1"]);
        assert_eq!(
            expand(&input, "mappings.*.primary_channel_id"),
            ["mappings.0.primary_channel_id", "mappings.1.primary_channel_id"]
        );
        assert!(expand(&input, "missing.*").is_empty());
    }

    #[test]
    fn reads_values_as_laravel_does() {
        assert_eq!(as_integer(&json!("12")), Some(12));
        assert_eq!(as_integer(&json!(3.0)), Some(3));
        assert_eq!(as_integer(&json!("1.5")), None);
        assert_eq!(as_boolean(&json!("1")), Some(true));
        assert_eq!(as_boolean(&json!("true")), None);
        assert_eq!(as_number(&json!("2.5")).and_then(|number| number.as_f64()), Some(2.5));
        assert_eq!(as_number(&json!("abc")), None);
        assert!(is_url("https://example.com/a"));
        assert!(!is_url("not a url"));
    }

    #[test]
    fn summarizes_like_laravel() {
        let mut errors = Errors::default();
        errors.add("name", "The name field is required.".into());
        errors.add("type", "The selected type is invalid.".into());
        errors.add("type", "Another.".into());
        let response = errors.json();
        assert_eq!(response.status(), 422);
    }
}
