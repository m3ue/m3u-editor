//! Laravel's `Validator` for the rules the Xtream API's JSON actions use: which attributes
//! fail, in rule order. A blank string skips every rule but `required`, as Laravel's
//! `presentOrRuleIsImplicit()` does (the editor has no `TrimStrings` or
//! `ConvertEmptyStringsToNull` middleware).

use serde_json::Value;

use crate::http::input::Input;
use crate::support::json as php;
use crate::support::pcre::Pattern;

/// A validation rule, as the controller's `Validator::make()` rules use them.
#[derive(Clone, Copy)]
pub enum Rule {
    Required,
    Nullable,
    String,
    Integer,
    Array,
    /// `list`: an array whose keys are 0 to n-1 in order.
    List,
    Min(f64),
    Max(f64),
    In(&'static [&'static str]),
    Distinct,
    /// `distinct:strict`.
    DistinctStrict,
    Uuid,
    /// `regex:<pattern>`, a delimited PHP pattern.
    Regex(&'static str),
    /// A closure rule.
    Check(fn(&Value) -> bool),
    /// `gt:<field>`.
    Gt(&'static str),
}

/// PHP's `trim()` of a string with its default characters.
pub fn php_trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// `FILTER_VALIDATE_INT`.
pub fn is_integer(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            number.is_i64()
                || number
                    .as_f64()
                    .is_some_and(|float| float.fract() == 0.0 && float.abs() < 9.2e18)
        }
        Value::String(text) => {
            let text = text.trim_matches([' ', '\t', '\n', '\r', '\x0B']);
            let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
            !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'))
                && text.parse::<i64>().is_ok()
        }
        _ => false,
    }
}

/// `Str::isUuid()`.
fn is_uuid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, length)| group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// `array_is_list()` of a decoded value.
fn is_list(value: &Value) -> bool {
    match value {
        Value::Array(_) => true,
        Value::Object(map) => map.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

/// A value's siblings in the array an attribute (`parent.key`) belongs to.
fn siblings(input: &Input, attribute: &str) -> (String, Vec<(String, Value)>) {
    let (parent, key) = attribute.rsplit_once('.').unwrap_or(("", attribute));
    let siblings = match input.get(parent) {
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item.clone()))
            .collect(),
        Some(Value::Object(map)) => map.iter().map(|(key, item)| (key.clone(), item.clone())).collect(),
        _ => Vec::new(),
    };
    (key.to_owned(), siblings)
}

/// The validator's `isNumeric()`: `is_numeric()`, without vertical tabs or form feeds.
fn validator_numeric(value: &Value) -> bool {
    php::is_numeric(value) && value.as_str().is_none_or(|text| !text.contains(['\x0B', '\x0C']))
}

/// `validateGt()` against another field: numerically when both are numbers, else by size when
/// both are the same PHP type.
fn greater_than(value: &Value, other: Option<&Value>, numeric_rule: bool, size: &dyn Fn(&Value) -> f64) -> bool {
    let Some(other) = other else {
        return false;
    };
    if numeric_rule && validator_numeric(value) && validator_numeric(other) {
        return php::float(value) > php::float(other);
    }
    let same_type = std::mem::discriminant(value) == std::mem::discriminant(other)
        && (!value.is_number() || value.is_f64() == other.is_f64());
    same_type && size(value) > size(other)
}

/// `Validator::make($data, $rules)->errors()->keys()`: the attributes that fail, in rule
/// order (a `.*` rule expanded over the array's keys where it stands).
pub fn failing_fields(input: &Input, rules: &[(&str, &[Rule])]) -> Vec<String> {
    let mut attributes: Vec<(String, &[Rule])> = Vec::new();
    for (name, rules) in rules {
        match name.strip_suffix(".*") {
            Some(parent) => {
                let keys: Vec<String> = match input.get(parent) {
                    Some(Value::Array(items)) => (0..items.len()).map(|index| index.to_string()).collect(),
                    Some(Value::Object(map)) => map.keys().cloned().collect(),
                    _ => Vec::new(),
                };
                attributes.extend(keys.into_iter().map(|key| (format!("{parent}.{key}"), *rules)));
            }
            None => attributes.push(((*name).to_owned(), *rules)),
        }
    }
    attributes
        .into_iter()
        .filter(|(attribute, rules)| !passes(input, attribute, rules))
        .map(|(attribute, _)| attribute)
        .collect()
}

fn passes(input: &Input, attribute: &str, rules: &[Rule]) -> bool {
    let value = input.get(attribute);
    let nullable = rules.iter().any(|rule| matches!(rule, Rule::Nullable));
    let numeric = rules.iter().any(|rule| matches!(rule, Rule::Integer));
    // `getSize()`: a number for numeric rules, a count for arrays, else the length
    let size = |value: &Value| match value {
        _ if numeric && php::is_numeric(value) => php::float(value),
        Value::Array(items) => items.len() as f64,
        Value::Object(map) => map.len() as f64,
        other => php::to_string(other).chars().count() as f64,
    };
    for rule in rules {
        if let Rule::Required = rule {
            let filled = match value {
                None | Some(Value::Null) => false,
                Some(Value::String(text)) => !php_trim(text).is_empty(),
                Some(Value::Array(items)) => !items.is_empty(),
                Some(Value::Object(map)) => !map.is_empty(),
                Some(_) => true,
            };
            if !filled {
                return false;
            }
            continue;
        }
        // Other rules skip a missing or blank value, and a null one when nullable
        let Some(value) = value else {
            continue;
        };
        if matches!(value, Value::String(text) if php_trim(text).is_empty()) || (nullable && value.is_null()) {
            continue;
        }
        let ok = match rule {
            Rule::Required | Rule::Nullable => true,
            Rule::String => value.is_string(),
            Rule::Integer => is_integer(value),
            Rule::Array => value.is_array() || value.is_object(),
            Rule::List => is_list(value),
            Rule::Min(min) => size(value) >= *min,
            Rule::Max(max) => size(value) <= *max,
            // `in_array((string) $value, $parameters, true)`
            Rule::In(allowed) => {
                !(value.is_array() || value.is_object()) && allowed.contains(&php::to_string(value).as_str())
            }
            Rule::Distinct | Rule::DistinctStrict => {
                let (key, siblings) = siblings(input, attribute);
                let strict = matches!(rule, Rule::DistinctStrict);
                !siblings.iter().any(|(other, item)| {
                    other != &key
                        && if strict {
                            item == value
                        } else {
                            php::loose_eq(value, item)
                        }
                })
            }
            Rule::Uuid => is_uuid(value),
            Rule::Regex(pattern) => {
                (value.is_string() || value.is_number())
                    && Pattern::compile(pattern).is_ok_and(|pattern| pattern.is_match(&php::to_string(value)))
            }
            Rule::Check(check) => check(value),
            Rule::Gt(other) => greater_than(value, input.get(other), numeric, &size),
        };
        if !ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_integers_as_filter_var_does() {
        for valid in [
            json!(5),
            json!("12"),
            json!(" 7 "),
            json!("+3"),
            json!("-0"),
            json!(2.0),
            json!(true),
        ] {
            assert!(is_integer(&valid), "{valid}");
        }
        for invalid in [
            json!("012"),
            json!("1.5"),
            json!(2.5),
            json!(false),
            json!(null),
            json!("abc"),
            json!([1]),
        ] {
            assert!(!is_integer(&invalid), "{invalid}");
        }
    }

    #[test]
    fn recognizes_uuids_and_lists() {
        assert!(is_uuid(&json!("0190F2C1-1111-7aaa-8bbb-0123456789ab")));
        assert!(!is_uuid(&json!("0190f2c1-1111-7aaa-8bbb-0123456789a")));
        assert!(!is_uuid(&json!(5)));
        assert!(is_list(&json!(["a"])));
        assert!(is_list(&json!({"0": "a", "1": "b"})));
        assert!(!is_list(&json!({"1": "a"})));
    }
}
