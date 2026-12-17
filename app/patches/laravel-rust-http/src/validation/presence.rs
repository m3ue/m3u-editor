use super::decoded::Decoded;
use super::messages::Message;
use super::rules::RuleCondition;
use super::{Field, blank};
use crate::http::input::InputValue;

pub(super) fn filled_when_present(field: &Field<'_>) -> Option<Message> {
    (field.is_present() && !field.is_filled()).then(|| Message::rule("filled"))
}

pub(super) fn prohibits(field: &Field<'_>, others: &[String]) -> Option<Message> {
    (field.is_filled() && any_filled(field, others))
        .then(|| Message::rule("prohibits").with("other", labels(field, others)))
}

pub(super) fn expect(field: &Field<'_>, rule: &'static str, valid: fn(&Field<'_>) -> bool) -> Option<Message> {
    (!valid(field)).then(|| Message::rule(rule))
}

pub(super) fn required_if(field: &Field<'_>, other: &str, value: &RuleCondition) -> Option<Message> {
    if field.is_filled() || !field.other_has_value(other) {
        return None;
    }
    equals_failure(field, "required_if", other, value, false)
}

pub(super) fn if_equals(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    value: &RuleCondition,
    valid: fn(&Field<'_>) -> bool,
) -> Option<Message> {
    equals_failure(field, rule, other, value, valid(field))
}

fn equals_failure(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    value: &RuleCondition,
    valid: bool,
) -> Option<Message> {
    let actual = field.other_decoded(other);
    (value.matches(&actual) && !valid).then(|| {
        Message::rule(rule)
            .with("other", field.other_label(other))
            .with("value", actual.display_for_message(field.get(other)))
    })
}

pub(super) fn unless_equals(
    field: &Field<'_>,
    rule: &'static str,
    parameter: &'static str,
    other: &str,
    value: &RuleCondition,
    valid: fn(&Field<'_>) -> bool,
) -> Option<Message> {
    let actual = field.other_decoded(other);
    (!value.matches(&actual) && !valid(field)).then(|| {
        Message::rule(rule)
            .with("other", field.other_label(other))
            .with(parameter, value.display())
    })
}

pub(super) fn when_other(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    active: fn(&Decoded<'_>, bool) -> bool,
    valid: fn(&Field<'_>) -> bool,
) -> Option<Message> {
    let other_present = field.other_has_value(other);
    let other_decoded = field.other_decoded(other);
    (active(&other_decoded, other_present) && !valid(field))
        .then(|| Message::rule(rule).with("other", field.other_label(other)))
}

pub(super) fn with_others(
    field: &Field<'_>,
    rule: &'static str,
    others: &[String],
    active: fn(&Field<'_>, &[String]) -> bool,
    valid: fn(&Field<'_>) -> bool,
) -> Option<Message> {
    (active(field, others) && !valid(field)).then(|| Message::rule(rule).with("values", labels(field, others)))
}

pub(super) fn any_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| field.other_is_filled(other))
}

pub(super) fn all_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| field.other_is_filled(other))
}

pub(super) fn any_empty(field: &Field<'_>, others: &[String]) -> bool {
    !all_filled(field, others)
}

pub(super) fn all_empty(field: &Field<'_>, others: &[String]) -> bool {
    !any_filled(field, others)
}

pub(super) fn any_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| field.other_is_present(other))
}

pub(super) fn all_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| field.other_is_present(other))
}

pub(super) fn present(field: &Field<'_>) -> bool {
    field.is_present()
}

pub(super) fn missing(field: &Field<'_>) -> bool {
    !field.is_present()
}

pub(super) fn filled(field: &Field<'_>) -> bool {
    field.is_filled()
}

pub(super) fn empty(field: &Field<'_>) -> bool {
    !field.is_filled()
}

pub(super) fn accepted(field: &Field<'_>) -> bool {
    decoded_accepted(field.decoded, field.is_present())
}

pub(super) fn declined(field: &Field<'_>) -> bool {
    decoded_declined(field.decoded, field.is_present())
}

pub(super) fn decoded_accepted(decoded: &Decoded<'_>, present: bool) -> bool {
    present && decoded.as_bool() == Some(true)
}

pub(super) fn decoded_declined(decoded: &Decoded<'_>, present: bool) -> bool {
    present && decoded.as_bool() == Some(false)
}

fn labels(field: &Field<'_>, others: &[String]) -> String {
    others
        .iter()
        .map(|other| field.other_label(other))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Parses a submitted value as a boolean using the single accepted/declined vocabulary shared by
/// validation rules and typed deserialization.
pub(super) fn parse_bool(value: &InputValue) -> Option<bool> {
    use crate::http::input::InputKind;

    match value.kind() {
        InputKind::Bool(value) => Some(value),
        InputKind::Number(number) => match number.as_i64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        InputKind::String(text) => parse_bool_str(text),
        _ => None,
    }
}

pub(super) fn parse_bool_str(text: &str) -> Option<bool> {
    match text {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

pub(super) fn raw_filled(submitted: Option<&InputValue>) -> bool {
    use crate::http::input::InputKind;

    match submitted.map(InputValue::kind) {
        None | Some(InputKind::Null) => false,
        Some(InputKind::String(value)) => !blank(value),
        Some(InputKind::Array(value)) => !value.is_empty(),
        Some(InputKind::Object(value)) => !value.is_empty(),
        Some(_) => true,
    }
}
