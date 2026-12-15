//! Live projection of decoded Rust values for single-interpreter Decode-First validation.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::{
    NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8, NonZeroU16, NonZeroU32,
    NonZeroU64, NonZeroU128, NonZeroUsize,
};
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::numeric::Decimal as RuleDecimal;
use super::presence::{parse_bool, parse_bool_str};
use super::typed;
use super::{Rules, Sometimes, blank, sorted_list_entries};
use crate::http::UploadedFile;
use crate::http::input::{InputNumber, InputObject, InputValue};

/// Whether validation runs on a request body (`Valid<T>`) or query parameters (`#[laravel::query]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValidationMode {
    /// Request validation: unsubmitted fields with `#[serde(default)]` don't satisfy presence rules.
    Request,
    /// Query validation: serde defaults are active values for rules and cross-field conditions.
    Query,
}

/// A string transformation declared with `#[transform(..)]` on an input struct field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform {
    Lowercase,
    Uppercase,
}

impl TextTransform {
    pub(crate) fn apply(self, text: &str) -> String {
        match self {
            Self::Lowercase => text.to_lowercase(),
            Self::Uppercase => text.to_uppercase(),
        }
    }
}

fn transform_input_value(value: &InputValue, transform: TextTransform) -> InputValue {
    match value {
        InputValue::String(text) => InputValue::String(transform.apply(text)),
        InputValue::Array(items) => InputValue::Array(
            items
                .iter()
                .map(|item| transform_input_value(item, transform))
                .collect(),
        ),
        InputValue::Object(object) => InputValue::Object(
            object
                .iter()
                .map(|(k, v)| (k.clone(), transform_input_value(v, transform)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Applies a [`TextTransform`] to a string field (or container of strings) after request binding.
#[diagnostic::on_unimplemented(
    message = "`#[transform(..)]` can only be used on string fields",
    label = "`{Self}` isn't a string field type",
    note = "`#[transform(..)]` supports `String` and `Option`, `Sometimes`, `Box`, `Vec`, sets, maps, and `Newtype` wrappers of `String`"
)]
pub trait TransformText {
    fn transform_text(&mut self, transform: TextTransform);
}

impl TransformText for String {
    fn transform_text(&mut self, transform: TextTransform) {
        *self = transform.apply(self);
    }
}

impl<T: TransformText> TransformText for Option<T> {
    fn transform_text(&mut self, transform: TextTransform) {
        if let Some(inner) = self {
            inner.transform_text(transform);
        }
    }
}

impl<T: TransformText> TransformText for Sometimes<T> {
    fn transform_text(&mut self, transform: TextTransform) {
        if let Self::Present(inner) = self {
            inner.transform_text(transform);
        }
    }
}

impl<T: TransformText + ?Sized> TransformText for Box<T> {
    fn transform_text(&mut self, transform: TextTransform) {
        (**self).transform_text(transform);
    }
}

impl<T: TransformText> TransformText for Vec<T> {
    fn transform_text(&mut self, transform: TextTransform) {
        for item in self {
            item.transform_text(transform);
        }
    }
}

impl<T: TransformText + Eq + Hash, S: BuildHasher> TransformText for HashSet<T, S> {
    fn transform_text(&mut self, transform: TextTransform) {
        let items: Vec<T> = self
            .drain()
            .map(|mut item| {
                item.transform_text(transform);
                item
            })
            .collect();
        self.extend(items);
    }
}

impl<T: TransformText + Ord> TransformText for BTreeSet<T> {
    fn transform_text(&mut self, transform: TextTransform) {
        let items: Vec<T> = std::mem::take(self)
            .into_iter()
            .map(|mut item| {
                item.transform_text(transform);
                item
            })
            .collect();
        self.extend(items);
    }
}

impl<T: TransformText + Eq + Hash, S: BuildHasher> TransformText for IndexSet<T, S> {
    fn transform_text(&mut self, transform: TextTransform) {
        let items: Vec<T> = self
            .drain(..)
            .map(|mut item| {
                item.transform_text(transform);
                item
            })
            .collect();
        self.extend(items);
    }
}

impl<K, V: TransformText, S> TransformText for HashMap<K, V, S> {
    fn transform_text(&mut self, transform: TextTransform) {
        for value in self.values_mut() {
            value.transform_text(transform);
        }
    }
}

impl<K, V: TransformText> TransformText for BTreeMap<K, V> {
    fn transform_text(&mut self, transform: TextTransform) {
        for value in self.values_mut() {
            value.transform_text(transform);
        }
    }
}

impl<K, V: TransformText, S> TransformText for IndexMap<K, V, S> {
    fn transform_text(&mut self, transform: TextTransform) {
        for value in self.values_mut() {
            value.transform_text(transform);
        }
    }
}

/// Shared decode metadata passed while projecting a decoded Rust value into [`Decoded`].
#[derive(Clone, Copy, Debug)]
pub struct ProjectContext {
    pub(crate) has_confirmed: bool,
    pub(crate) text_transform: Option<TextTransform>,
}

impl ProjectContext {
    #[must_use]
    pub const fn new(has_confirmed: bool) -> Self {
        Self {
            has_confirmed,
            text_transform: None,
        }
    }

    #[must_use]
    pub const fn with_transform(self, text_transform: Option<TextTransform>) -> Self {
        Self { text_transform, ..self }
    }

    pub const fn has_confirmed(&self) -> bool {
        self.has_confirmed
    }
}

/// A borrowed [`Decoded`] node from a projected struct, or an on-the-fly [`Decoded::Raw`] /
/// [`Decoded::Missing`] node for untyped or standalone `Rules::validate` lookups.
pub(crate) enum DecodedRef<'a> {
    Borrowed(&'a Decoded<'a>),
    Owned(Decoded<'a>),
}

impl<'a> std::ops::Deref for DecodedRef<'a> {
    type Target = Decoded<'a>;

    fn deref(&self) -> &Decoded<'a> {
        match self {
            Self::Borrowed(decoded) => decoded,
            Self::Owned(decoded) => decoded,
        }
    }
}

/// A live view of a decoded Rust value (or raw [`InputValue`] in standalone `Rules::validate`).
pub enum Decoded<'a> {
    Missing,
    Null,
    Bool(bool),
    Int(i128),
    UInt(u128),
    F32(f32),
    F64(f64),
    Decimal(crate::numeric::Decimal),
    String(String),
    Uuid(uuid::Uuid),
    Ulid(ulid::Ulid),
    Ip(IpAddr),
    Timestamp(jiff::Timestamp),
    Date(jiff::civil::Date),
    DateTime(jiff::civil::DateTime),
    Time(jiff::civil::Time),
    ZonedDateTime(jiff::ZonedDateTime),
    SignedDuration(jiff::SignedDuration),
    Duration(Duration),
    File(UploadedFile),
    Json(Value),
    Struct(DecodedStruct<'a>),
    List(Vec<Decoded<'a>>),
    Set(DecodedSet<'a>),
    Map(DecodedMap<'a>),
    /// Untyped input, compared as strict JSON (for [`Rules`] without a struct).
    Raw(&'a InputValue),
}

impl fmt::Debug for Decoded<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("Missing"),
            Self::Null => f.write_str("Null"),
            Self::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
            Self::Int(v) => f.debug_tuple("Int").field(v).finish(),
            Self::UInt(v) => f.debug_tuple("UInt").field(v).finish(),
            Self::F32(v) => f.debug_tuple("F32").field(v).finish(),
            Self::F64(v) => f.debug_tuple("F64").field(v).finish(),
            Self::Decimal(v) => f.debug_tuple("Decimal").field(v).finish(),
            Self::String(v) => f.debug_tuple("String").field(v).finish(),
            Self::Uuid(v) => f.debug_tuple("Uuid").field(v).finish(),
            Self::Ulid(v) => f.debug_tuple("Ulid").field(v).finish(),
            Self::Ip(v) => f.debug_tuple("Ip").field(v).finish(),
            Self::Timestamp(v) => f.debug_tuple("Timestamp").field(v).finish(),
            Self::Date(v) => f.debug_tuple("Date").field(v).finish(),
            Self::DateTime(v) => f.debug_tuple("DateTime").field(v).finish(),
            Self::Time(v) => f.debug_tuple("Time").field(v).finish(),
            Self::ZonedDateTime(v) => f.debug_tuple("ZonedDateTime").field(v).finish(),
            Self::SignedDuration(v) => f.debug_tuple("SignedDuration").field(v).finish(),
            Self::Duration(v) => f.debug_tuple("Duration").field(v).finish(),
            Self::File(v) => f.debug_tuple("File").field(v).finish(),
            Self::Json(v) => f.debug_tuple("Json").field(v).finish(),
            Self::Struct(s) => f.debug_struct("Struct").field("fields", &s.fields).finish(),
            Self::List(items) => f.debug_tuple("List").field(items).finish(),
            Self::Set(set) => f.debug_tuple("Set").field(set).finish(),
            Self::Map(map) => f.debug_tuple("Map").field(map).finish(),
            Self::Raw(v) => f.debug_tuple("Raw").field(v).finish(),
        }
    }
}

pub struct DecodedStruct<'a> {
    pub rules: fn() -> Rules,
    pub fields: IndexMap<&'static str, DecodedField<'a>>,
}

impl fmt::Debug for DecodedStruct<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedStruct").field("fields", &self.fields).finish()
    }
}

pub struct DecodedField<'a> {
    pub value: Decoded<'a>,
    pub is_sometimes: bool,
    pub is_option: bool,
    pub confirm: Option<Box<dyn ConfirmOps + 'a>>,
}

impl fmt::Debug for DecodedField<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedField")
            .field("value", &self.value)
            .field("is_sometimes", &self.is_sometimes)
            .field("is_option", &self.is_option)
            .finish()
    }
}

#[derive(Debug)]
pub struct DecodedSet<'a> {
    pub len: usize,
    pub items: Vec<Decoded<'a>>,
}

#[derive(Debug)]
pub struct DecodedMap<'a> {
    pub len: usize,
    pub entries: Vec<(String, Decoded<'a>, Decoded<'a>)>,
    pub has_colliding_keys: bool,
}

/// Type-erased confirmation check that decodes `<field>_confirmation` as the exact field type `T`.
pub trait ConfirmOps: Send + Sync {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>);
}

struct ProjectConfirm<'a, T: Project + DeserializeOwned + Sync + 'static>(&'a T);

impl<T: Project + DeserializeOwned + Sync + 'static> ConfirmOps for ProjectConfirm<'_, T> {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>) {
        let (decoded, passwords) = typed::deserialize_value_with_passwords::<T>(confirmation);
        let ctx = ProjectContext::new(false);
        let left = self.0.project(None, &ctx);
        let matched = decoded.is_ok_and(|mut other| {
            other.transform();
            left == other.project(Some(confirmation), &ctx)
        });
        (matched, passwords)
    }
}

struct ProjectConfirmTransformed<'a, T: Project + TransformText + DeserializeOwned + Sync + 'static>(
    &'a T,
    TextTransform,
);

impl<T: Project + TransformText + DeserializeOwned + Sync + 'static> ConfirmOps for ProjectConfirmTransformed<'_, T> {
    fn confirm(&self, confirmation: &InputValue) -> (bool, Vec<Vec<String>>) {
        let (decoded, passwords) = typed::deserialize_value_with_passwords::<T>(confirmation);
        let ctx = ProjectContext::new(false).with_transform(Some(self.1));
        let left = self.0.project(None, &ctx);
        let matched = decoded.is_ok_and(|mut other| {
            other.transform_text(self.1);
            left == other.project(Some(confirmation), &ctx)
        });
        (matched, passwords)
    }
}

impl<'a> Decoded<'a> {
    /// Materializes a projected struct as an [`InputObject`] for standalone [`Validate::validate`]
    /// calls so built-in rules, `confirmed`, and custom [`ValidationRule`](super::ValidationRule)s
    /// see the struct's fields in `field.value` and `field.input`.
    pub(crate) fn to_input_object(&self) -> InputObject {
        match self {
            Self::Struct(s) => s
                .fields
                .iter()
                .filter_map(|(&name, field)| {
                    if field.value.is_missing() {
                        return None;
                    }
                    if field.is_option && !field.is_sometimes && field.value.is_null() {
                        return None;
                    }
                    Some((name.to_owned(), field.value.to_input_value()))
                })
                .collect(),
            _ => InputObject::new(),
        }
    }

    pub(crate) fn to_input_value(&self) -> InputValue {
        match self {
            Self::Missing | Self::Null => InputValue::Null,
            Self::Bool(b) => InputValue::Bool(*b),
            Self::Int(n) => InputValue::Number(InputNumber::from(*n)),
            Self::UInt(n) => InputValue::Number(InputNumber::from(*n)),
            Self::F32(n) => InputNumber::from_f64(f64::from(*n))
                .map_or_else(|| InputValue::String(n.to_string()), InputValue::Number),
            Self::F64(n) => {
                InputNumber::from_f64(*n).map_or_else(|| InputValue::String(n.to_string()), InputValue::Number)
            }
            Self::Decimal(d) => InputValue::String(d.to_string()),
            Self::String(s) => InputValue::String(s.clone()),
            Self::Uuid(u) => InputValue::String(u.to_string()),
            Self::Ulid(u) => InputValue::String(u.to_string()),
            Self::Ip(ip) => InputValue::String(ip.to_string()),
            Self::Timestamp(t) => InputValue::String(t.to_string()),
            Self::Date(d) => InputValue::String(d.to_string()),
            Self::DateTime(dt) => InputValue::String(dt.to_string()),
            Self::Time(t) => InputValue::String(t.to_string()),
            Self::ZonedDateTime(z) => InputValue::String(z.to_string()),
            Self::SignedDuration(d) => InputValue::String(d.to_string()),
            Self::Duration(d) => InputValue::String(format!("{d:?}")),
            Self::File(f) => InputValue::File(f.clone()),
            Self::Json(v) => InputValue::from(v.clone()),
            Self::Struct(_) => InputValue::Object(self.to_input_object()),
            Self::List(items) => InputValue::Array(items.iter().map(Self::to_input_value).collect()),
            Self::Set(set) => InputValue::Array(set.items.iter().map(Self::to_input_value).collect()),
            Self::Map(map) => InputValue::Object(
                map.entries
                    .iter()
                    .map(|(k, _, v)| (k.clone(), v.to_input_value()))
                    .collect(),
            ),
            Self::Raw(raw) => (*raw).clone(),
        }
    }

    pub(crate) fn is_null(&self) -> bool {
        matches!(self, Self::Null | Self::Json(Value::Null) | Self::Raw(InputValue::Null))
    }

    pub(crate) fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub(crate) fn is_filled(&self) -> bool {
        match self {
            Self::Missing | Self::Null => false,
            Self::String(text) => !blank(text),
            Self::List(items) => !items.is_empty(),
            Self::Set(set) => set.len > 0,
            Self::Map(map) => map.len > 0,
            Self::Struct(s) => !s.fields.is_empty(),
            Self::Json(value) => match value {
                Value::Null => false,
                Value::String(text) => !blank(text),
                Value::Array(items) => !items.is_empty(),
                Value::Object(map) => !map.is_empty(),
                _ => true,
            },
            Self::Raw(value) => super::presence::raw_filled(Some(value)),
            _ => true,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            Self::Json(Value::String(text)) => Some(text),
            Self::Raw(InputValue::String(text)) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn is_string_like(&self) -> bool {
        matches!(
            self,
            Self::String(_)
                | Self::Uuid(_)
                | Self::Ulid(_)
                | Self::Ip(_)
                | Self::Timestamp(_)
                | Self::Date(_)
                | Self::DateTime(_)
                | Self::Time(_)
                | Self::ZonedDateTime(_)
                | Self::SignedDuration(_)
                | Self::Json(Value::String(_))
                | Self::Raw(InputValue::String(_))
        )
    }

    /// The string representation for text/format rules (`email`, `uuid`, `ip`, `regex`, etc.) on
    /// decoded string or parsed string-based Rust types.
    pub(crate) fn text_representation(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::String(text) => Some(Cow::Borrowed(text)),
            Self::Uuid(value) => Some(Cow::Owned(value.hyphenated().to_string())),
            Self::Ulid(value) => Some(Cow::Owned(value.to_string())),
            Self::Ip(value) => Some(Cow::Owned(value.to_string())),
            Self::Timestamp(value) => Some(Cow::Owned(value.to_string())),
            Self::Date(value) => Some(Cow::Owned(value.to_string())),
            Self::DateTime(value) => Some(Cow::Owned(value.to_string())),
            Self::Time(value) => Some(Cow::Owned(value.to_string())),
            Self::ZonedDateTime(value) => Some(Cow::Owned(value.to_string())),
            Self::SignedDuration(value) => Some(Cow::Owned(value.to_string())),
            Self::Json(Value::String(text)) => Some(Cow::Borrowed(text)),
            Self::Raw(InputValue::String(text)) => Some(Cow::Borrowed(text)),
            _ => None,
        }
    }

    /// Canonical text for string-or-number rules (`alpha_num`, `alpha_dash`, `regex`, `digits`,
    /// `starts_with`, `ends_with`).
    pub(crate) fn numeric_or_text(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Int(n) => Some(Cow::Owned(n.to_string())),
            Self::UInt(n) => Some(Cow::Owned(n.to_string())),
            Self::F32(n) => RuleDecimal::parse(&n.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::F64(n) => RuleDecimal::parse(&n.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::Decimal(d) => RuleDecimal::parse(&d.to_string())
                .and_then(|d| d.canonical_text())
                .map(Cow::Owned),
            Self::Json(Value::Number(n)) => Some(Cow::Owned(if n.is_f64() {
                super::messages::float_text(n.as_f64()?)
            } else {
                n.to_string()
            })),
            Self::Raw(InputValue::Number(n)) => Some(Cow::Owned(if n.is_f64() {
                super::messages::float_text(n.as_f64()?)
            } else {
                n.to_string()
            })),
            other => other.text_representation(),
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(1) | Self::UInt(1) => Some(true),
            Self::Int(0) | Self::UInt(0) => Some(false),
            Self::String(text) => parse_bool_str(text),
            Self::Json(value) => parse_bool(&InputValue::from(value.clone())),
            Self::Raw(value) => parse_bool(value),
            _ => None,
        }
    }

    pub(super) fn as_rule_decimal(&self) -> Option<RuleDecimal> {
        match self {
            Self::Int(n) => RuleDecimal::parse(&n.to_string()),
            Self::UInt(n) => RuleDecimal::parse(&n.to_string()),
            Self::F32(n) => n.is_finite().then(|| RuleDecimal::parse(&n.to_string())).flatten(),
            Self::F64(n) => n.is_finite().then(|| RuleDecimal::parse(&n.to_string())).flatten(),
            Self::Decimal(d) => RuleDecimal::parse(&d.to_string()),
            Self::String(text) => RuleDecimal::parse(text),
            Self::Json(Value::Number(n)) => RuleDecimal::parse(&n.to_string()),
            Self::Json(Value::String(text)) => RuleDecimal::parse(text),
            Self::Raw(value) => RuleDecimal::from_value(Some(value)),
            _ => None,
        }
    }

    pub(crate) fn display_for_message(&self, raw: Option<&InputValue>) -> String {
        if let Some(raw) = raw {
            return super::messages::display_value(raw);
        }
        match self {
            Self::Missing | Self::Null => "empty".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::UInt(n) => n.to_string(),
            Self::F32(n) => super::messages::float_text(f64::from(*n)),
            Self::F64(n) => super::messages::float_text(*n),
            Self::Decimal(d) => d.to_string(),
            Self::String(s) => s.clone(),
            Self::Uuid(u) => u.to_string(),
            Self::Ulid(u) => u.to_string(),
            Self::Ip(ip) => ip.to_string(),
            Self::Timestamp(t) => t.to_string(),
            Self::Date(d) => d.to_string(),
            Self::DateTime(dt) => dt.to_string(),
            Self::Time(t) => t.to_string(),
            Self::ZonedDateTime(z) => z.to_string(),
            Self::SignedDuration(d) => d.to_string(),
            Self::Duration(d) => format!("{d:?}"),
            Self::File(f) => f.client_name().to_owned(),
            Self::Json(v) => super::messages::display_value(&InputValue::from(v.clone())),
            Self::Raw(v) => super::messages::display_value(v),
            Self::Struct(_) | Self::List(_) | Self::Set(_) | Self::Map(_) => "array".to_owned(),
        }
    }

    /// Checks whether this decoded value equals a choice string from `one_of` / `not_one_of`.
    pub(crate) fn matches_choice(&self, expected: &str) -> bool {
        match self {
            Self::Missing => false,
            Self::Null => expected.is_empty(),
            Self::Bool(actual) => parse_bool_str(expected) == Some(*actual),
            Self::Int(_) | Self::UInt(_) | Self::Decimal(_) => {
                RuleDecimal::parse(expected).is_some_and(|exp| self.as_rule_decimal().as_ref() == Some(&exp))
            }
            Self::F32(actual) => {
                #[expect(clippy::cast_possible_truncation, reason = "matches f32 decoding")]
                let parsed = expected
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(|n| n as f32)
                    .filter(|n| n.is_finite());
                parsed.is_some_and(|exp| *actual == exp)
            }
            Self::F64(actual) => expected
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .is_some_and(|exp| *actual == exp),
            Self::String(actual) => actual == expected,
            Self::Uuid(actual) => uuid::Uuid::try_parse(expected).ok() == Some(*actual),
            Self::Ulid(actual) => {
                super::text::ulid(expected) && ulid::Ulid::from_string(expected).ok() == Some(*actual)
            }
            Self::Ip(actual) => expected.parse::<IpAddr>().ok() == Some(*actual),
            Self::Timestamp(actual) => expected.parse::<jiff::Timestamp>().ok() == Some(*actual),
            Self::Date(actual) => expected.parse::<jiff::civil::Date>().ok() == Some(*actual),
            Self::DateTime(actual) => expected.parse::<jiff::civil::DateTime>().ok() == Some(*actual),
            Self::Time(actual) => expected.parse::<jiff::civil::Time>().ok() == Some(*actual),
            Self::ZonedDateTime(actual) => expected.parse::<jiff::ZonedDateTime>().ok().as_ref() == Some(actual),
            Self::SignedDuration(actual) => expected.parse::<jiff::SignedDuration>().ok() == Some(*actual),
            Self::Raw(raw) => super::text::raw_scalar_text(raw).is_some_and(|text| text == expected),
            Self::Json(value) => {
                let input = InputValue::from(value.clone());
                super::text::raw_scalar_text(&input).is_some_and(|text| text == expected)
            }
            Self::Duration(_) | Self::File(_) | Self::Struct(_) | Self::List(_) | Self::Set(_) | Self::Map(_) => false,
        }
    }

    /// Checks whether this decoded value matches a rule condition value (`required_if`, `prohibited_if`,
    /// `contains`, `doesnt_contain`, etc.).
    pub(crate) fn matches_condition(&self, expected: &InputValue) -> bool {
        if let Self::Raw(raw) = self {
            return raw_matches_condition(raw, expected);
        }
        if let Self::Json(json) = self {
            let raw = InputValue::from(json.clone());
            return raw_matches_condition(&raw, expected);
        }

        match expected {
            InputValue::Null => self.is_null() || self.is_missing(),
            InputValue::Bool(exp) => self.as_bool() == Some(*exp),
            InputValue::Number(exp) => match self {
                Self::Bool(actual) => match exp.as_i64() {
                    Some(1) => *actual,
                    Some(0) => !*actual,
                    _ => false,
                },
                Self::F32(actual) => {
                    #[expect(clippy::cast_possible_truncation, reason = "matches f32 decoding")]
                    let parsed = exp.as_f64().map(|n| n as f32).filter(|n| n.is_finite());
                    parsed.is_some_and(|n| *actual == n)
                }
                Self::F64(actual) => exp.as_f64().filter(|n| n.is_finite()).is_some_and(|n| *actual == n),
                Self::Int(_) | Self::UInt(_) | Self::Decimal(_) | Self::String(_) => {
                    RuleDecimal::parse(exp.as_str()).is_some_and(|n| self.as_rule_decimal().as_ref() == Some(&n))
                }
                _ => false,
            },
            InputValue::String(exp) => match self {
                Self::String(actual) => actual == exp,
                Self::Bool(actual) => parse_bool_str(exp) == Some(*actual),
                Self::Int(_)
                | Self::UInt(_)
                | Self::Decimal(_)
                | Self::F32(_)
                | Self::F64(_)
                | Self::Uuid(_)
                | Self::Ulid(_)
                | Self::Ip(_)
                | Self::Timestamp(_)
                | Self::Date(_)
                | Self::DateTime(_)
                | Self::Time(_)
                | Self::ZonedDateTime(_)
                | Self::SignedDuration(_) => self.matches_choice(exp),
                _ => false,
            },
            InputValue::File(exp) => matches!(self, Self::File(actual) if actual.same(exp)),
            InputValue::Array(exp_items) => match self {
                Self::List(items) => {
                    if items.len() != exp_items.len() {
                        return false;
                    }
                    for (item, exp) in items.iter().zip(exp_items) {
                        if !item.matches_condition(exp) {
                            return false;
                        }
                    }
                    true
                }
                Self::Set(set) => {
                    let mut matched = vec![false; set.items.len()];
                    for exp in exp_items {
                        let mut found = false;
                        for (idx, item) in set.items.iter().enumerate() {
                            if item.matches_condition(exp) {
                                matched[idx] = true;
                                found = true;
                            }
                        }
                        if !found {
                            return false;
                        }
                    }
                    matched.into_iter().all(|m| m)
                }
                _ => false,
            },
            InputValue::Object(exp_map) => match self {
                Self::Duration(actual) => typed::deserialize_value::<Duration>(expected).ok() == Some(*actual),
                Self::Struct(s) => {
                    for (name, field) in &s.fields {
                        let exp_val = exp_map.get(*name).unwrap_or(&InputValue::Null);
                        if !field.value.matches_condition(exp_val) {
                            return false;
                        }
                    }
                    true
                }
                Self::Map(map) => {
                    if map.len != exp_map.len() {
                        return false;
                    }
                    for (key_str, _, val) in &map.entries {
                        let Some(exp_val) = exp_map.get(key_str) else {
                            return false;
                        };
                        if !val.matches_condition(exp_val) {
                            return false;
                        }
                    }
                    true
                }
                _ => false,
            },
        }
    }

    /// Strict membership comparison for `contains` / `doesnt_contain` (preserves JSON types on untyped `Raw`).
    pub(crate) fn matches_member(&self, expected: &InputValue) -> bool {
        match self {
            Self::Raw(raw) => raw_strict_eq(raw, expected),
            Self::Json(json) => raw_strict_eq(&InputValue::from(json.clone()), expected),
            Self::String(actual) => expected.as_str() == Some(actual.as_str()),
            other => other.matches_condition(expected),
        }
    }

    pub(crate) fn matches_confirmation(&self, confirmation: &InputValue) -> bool {
        match self {
            Self::Raw(raw) => raw_strict_eq(raw, confirmation),
            Self::Json(json) => raw_strict_eq(&InputValue::from(json.clone()), confirmation),
            Self::String(actual) => confirmation.as_str() == Some(actual.as_str()),
            Self::File(actual) => confirmation.as_file().is_some_and(|other| actual.same(other)),
            other => other.matches_member(confirmation),
        }
    }

    /// Looks up a child path (e.g. `shipping.country`, `items.0.sku`) inside this decoded tree.
    pub(crate) fn get_path<'s>(&'s self, path: &str, rules: &Rules) -> Option<(&'s Decoded<'a>, bool, bool)> {
        if let Some((head, tail)) = path.split_once('.') {
            let (child, _, _) = self.step_segment(head, rules)?;
            let child_rules = match child {
                Self::Struct(s) => Some((s.rules)()),
                _ => None,
            };
            let empty = Rules::new();
            return child.get_path(tail, child_rules.as_ref().unwrap_or(&empty));
        }
        self.step_segment(path, rules)
    }

    fn step_segment<'s>(&'s self, segment: &str, rules: &Rules) -> Option<(&'s Decoded<'a>, bool, bool)> {
        match self {
            Self::Struct(s) => {
                let primary = rules.primary_name(segment);
                s.fields
                    .get(primary)
                    .or_else(|| s.fields.get(segment))
                    .map(|field| (&field.value, field.is_sometimes, field.is_option))
            }
            Self::List(items) => {
                if !super::is_list_index(segment) {
                    return None;
                }
                let idx = segment.parse::<usize>().ok()?;
                items.get(idx).map(|item| (item, false, false))
            }
            Self::Map(map) => map
                .entries
                .iter()
                .find(|(key, _, _)| key == segment)
                .map(|(_, _, val)| (val, false, false)),
            _ => None,
        }
    }
}

fn raw_matches_condition(actual: &InputValue, expected: &InputValue) -> bool {
    match expected {
        InputValue::Bool(expected) => parse_bool(actual) == Some(*expected),
        InputValue::Number(expected) => RuleDecimal::parse(expected.as_str())
            .is_some_and(|expected| RuleDecimal::from_value(Some(actual)).as_ref() == Some(&expected)),
        InputValue::Null => actual.is_null(),
        InputValue::String(expected) => actual.as_str() == Some(expected.as_str()),
        InputValue::File(_) | InputValue::Array(_) | InputValue::Object(_) => raw_strict_eq(actual, expected),
    }
}

pub(crate) fn raw_strict_eq(left: &InputValue, right: &InputValue) -> bool {
    match (left, right) {
        (InputValue::Null, InputValue::Null) => true,
        (InputValue::Bool(a), InputValue::Bool(b)) => a == b,
        (InputValue::Number(a), InputValue::Number(b)) => super::numeric::same_number(a, b),
        (InputValue::String(a), InputValue::String(b)) => a == b,
        (InputValue::File(a), InputValue::File(b)) => a.same(b),
        (InputValue::Array(a), InputValue::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(l, r)| raw_strict_eq(l, r))
        }
        (InputValue::Object(a), InputValue::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, lv)| b.get(k).is_some_and(|rv| raw_strict_eq(lv, rv)))
        }
        _ => false,
    }
}

fn hash_raw_input<H: Hasher>(value: &InputValue, state: &mut H) {
    match value {
        InputValue::Null => 0_u8.hash(state),
        InputValue::Bool(b) => {
            1_u8.hash(state);
            b.hash(state);
        }
        InputValue::Number(n) => {
            2_u8.hash(state);
            n.is_f64().hash(state);
            if let Some(d) = RuleDecimal::parse(n.as_str()) {
                d.hash(state);
            } else {
                n.as_str().hash(state);
            }
        }
        InputValue::String(s) => {
            3_u8.hash(state);
            s.hash(state);
        }
        InputValue::File(f) => {
            4_u8.hash(state);
            f.size().hash(state);
            f.client_name().hash(state);
        }
        InputValue::Array(items) => {
            5_u8.hash(state);
            items.len().hash(state);
            for item in items {
                hash_raw_input(item, state);
            }
        }
        InputValue::Object(map) => {
            6_u8.hash(state);
            map.len().hash(state);
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(k, _)| *k);
            for (k, v) in entries {
                k.hash(state);
                hash_raw_input(v, state);
            }
        }
    }
}

fn is_numeric_decoded(d: &Decoded<'_>) -> bool {
    matches!(
        d,
        Decoded::Int(_) | Decoded::UInt(_) | Decoded::F32(_) | Decoded::F64(_) | Decoded::Decimal(_)
    )
}

impl PartialEq for Decoded<'_> {
    fn eq(&self, other: &Self) -> bool {
        if is_numeric_decoded(self) && is_numeric_decoded(other) {
            return match (self, other) {
                (Self::F32(a), Self::F32(b)) => a == b,
                (Self::F64(a), Self::F64(b)) => a == b,
                (Self::Decimal(a), Self::Decimal(b)) => a == b,
                (Self::Int(a), Self::Int(b)) => a == b,
                (Self::UInt(a), Self::UInt(b)) => a == b,
                _ => match (self.as_rule_decimal(), other.as_rule_decimal()) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                },
            };
        }
        match (self, other) {
            (Self::Missing, Self::Missing)
            | (Self::Null, Self::Null)
            | (Self::Null, Self::Raw(InputValue::Null))
            | (Self::Raw(InputValue::Null), Self::Null)
            | (Self::Null, Self::Json(Value::Null))
            | (Self::Json(Value::Null), Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Uuid(a), Self::Uuid(b)) => a == b,
            (Self::Ulid(a), Self::Ulid(b)) => a == b,
            (Self::Ip(a), Self::Ip(b)) => a == b,
            (Self::Timestamp(a), Self::Timestamp(b)) => a == b,
            (Self::Date(a), Self::Date(b)) => a == b,
            (Self::DateTime(a), Self::DateTime(b)) => a == b,
            (Self::Time(a), Self::Time(b)) => a == b,
            (Self::ZonedDateTime(a), Self::ZonedDateTime(b)) => a == b,
            (Self::SignedDuration(a), Self::SignedDuration(b)) => a == b,
            (Self::Duration(a), Self::Duration(b)) => a == b,
            (Self::File(a), Self::File(b)) => a.same(b),
            (Self::Json(a), Self::Json(b)) => raw_strict_eq(&InputValue::from(a.clone()), &InputValue::from(b.clone())),
            (Self::Raw(a), Self::Raw(b)) => raw_strict_eq(a, b),
            (Self::Struct(a), Self::Struct(b)) => {
                a.fields.len() == b.fields.len()
                    && a.fields
                        .iter()
                        .all(|(k, fa)| b.fields.get(k).is_some_and(|fb| fa.value == fb.value))
            }
            (Self::List(a), Self::List(b)) => a == b,
            // Hash lookups keep comparing large sets and maps linear...
            (Self::Set(a), Self::Set(b)) => {
                let items: HashSet<&Decoded<'_>> = b.items.iter().collect();
                a.len == b.len && a.items.iter().all(|item| items.contains(item))
            }
            (Self::Map(a), Self::Map(b)) => {
                let entries: HashSet<(&Decoded<'_>, &Decoded<'_>)> = b.entries.iter().map(|(_, k, v)| (k, v)).collect();
                a.len == b.len && a.entries.iter().all(|(_, k, v)| entries.contains(&(k, v)))
            }
            _ => false,
        }
    }
}

impl Eq for Decoded<'_> {}

impl Hash for Decoded<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if is_numeric_decoded(self) {
            10_u8.hash(state);
            if let Some(d) = self.as_rule_decimal() {
                d.hash(state);
            }
            return;
        }
        if self.is_null() {
            1_u8.hash(state);
            return;
        }
        match self {
            Self::Missing => 0_u8.hash(state),
            Self::Null => 1_u8.hash(state),
            Self::Bool(v) => {
                2_u8.hash(state);
                v.hash(state);
            }
            Self::String(v) => {
                3_u8.hash(state);
                v.hash(state);
            }
            Self::Uuid(v) => {
                4_u8.hash(state);
                v.hash(state);
            }
            Self::Ulid(v) => {
                5_u8.hash(state);
                v.hash(state);
            }
            Self::Ip(v) => {
                6_u8.hash(state);
                v.hash(state);
            }
            Self::Timestamp(v) => {
                8_u8.hash(state);
                v.hash(state);
            }
            Self::Date(v) => {
                9_u8.hash(state);
                v.hash(state);
            }
            Self::DateTime(v) => {
                11_u8.hash(state);
                v.hash(state);
            }
            Self::Time(v) => {
                12_u8.hash(state);
                v.hash(state);
            }
            Self::ZonedDateTime(v) => {
                13_u8.hash(state);
                v.hash(state);
            }
            Self::SignedDuration(v) => {
                14_u8.hash(state);
                v.hash(state);
            }
            Self::Duration(v) => {
                15_u8.hash(state);
                v.hash(state);
            }
            Self::File(v) => {
                17_u8.hash(state);
                v.size().hash(state);
                v.client_name().hash(state);
            }
            Self::Json(v) => {
                18_u8.hash(state);
                hash_raw_input(&InputValue::from(v.clone()), state);
            }
            Self::Raw(v) => {
                19_u8.hash(state);
                hash_raw_input(v, state);
            }
            Self::Struct(s) => {
                20_u8.hash(state);
                let mut entries: Vec<_> = s.fields.iter().collect();
                entries.sort_by_key(|(k, _)| *k);
                entries.len().hash(state);
                for (k, field) in entries {
                    k.hash(state);
                    field.value.hash(state);
                }
            }
            Self::List(items) => {
                21_u8.hash(state);
                items.hash(state);
            }
            Self::Set(set) => {
                22_u8.hash(state);
                let mut hashes = BTreeSet::new();
                for item in &set.items {
                    let mut h = DefaultHasher::new();
                    item.hash(&mut h);
                    hashes.insert(h.finish());
                }
                set.len.hash(state);
                hashes.hash(state);
            }
            Self::Map(map) => {
                23_u8.hash(state);
                let mut hashes = BTreeSet::new();
                for (_, k, v) in &map.entries {
                    let mut h = DefaultHasher::new();
                    k.hash(&mut h);
                    v.hash(&mut h);
                    hashes.insert(h.finish());
                }
                map.len.hash(state);
                hashes.hash(state);
            }
            Self::Int(_) | Self::UInt(_) | Self::F32(_) | Self::F64(_) | Self::Decimal(_) => {
                unreachable!("handled by numeric branch above")
            }
        }
    }
}

/// Projects a decoded Rust value `&T` into a [`Decoded`] view for validation rules.
///
/// Every field of a validated struct implements this trait. The framework implements it for text,
/// booleans, numbers, `Decimal`, dates and times, `Uuid`, `Ulid`, IP addresses, `Password`,
/// `UploadedFile`, `serde_json::Value` and `Map`, `Option`, `Sometimes`, `Box`, `Vec`, sets, maps, and
/// derived input structs. `#[derive(Enum)]` and `#[derive(Newtype)]` implement it for an
/// application's own enums and one-field structs.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a field of a validated struct",
    label = "`{Self}` isn't a form field type",
    note = "for a fieldless enum, derive `Enum`; for a one-field struct such as `struct Email(String)`, derive `Newtype`; for a nested object, derive `Validate` or use `#[laravel::input]`",
    note = "validated fields can't be tuples, enums with data, or types such as `Cell`, `Cow`, or `PathBuf`"
)]
pub trait Project {
    const HAS_TRANSFORM: bool = false;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a>;

    fn transform(&mut self) {}
}

impl Project for bool {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Bool(*self)
    }
}

macro_rules! impl_signed_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::Int(i128::from(*self))
                }
            }
        )+
    };
}

macro_rules! impl_unsigned_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::UInt(u128::from(*self))
                }
            }
        )+
    };
}

macro_rules! impl_nonzero_signed_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::Int(i128::from(self.get()))
                }
            }
        )+
    };
}

macro_rules! impl_nonzero_unsigned_project {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Project for $ty {
                fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
                    Decoded::UInt(u128::from(self.get()))
                }
            }
        )+
    };
}

impl_signed_project!(i8, i16, i32, i64, i128);
impl_unsigned_project!(u8, u16, u32, u64, u128);
impl_nonzero_signed_project!(NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128);
impl_nonzero_unsigned_project!(NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU128);

impl Project for isize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(*self as i128)
    }
}

impl Project for usize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(*self as u128)
    }
}

impl Project for NonZeroIsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(self.get() as i128)
    }
}

impl Project for NonZeroUsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(self.get() as u128)
    }
}

impl Project for f32 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::F32(*self)
    }
}

impl Project for f64 {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::F64(*self)
    }
}

impl Project for crate::numeric::Decimal {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Decimal(self.clone())
    }
}

impl Project for String {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.clone())
    }
}

impl Project for char {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_string())
    }
}

impl Project for crate::hash::Password {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.as_str().to_owned())
    }
}

impl Project for UploadedFile {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::File(self.clone())
    }
}

impl Project for uuid::Uuid {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Uuid(*self)
    }
}

impl Project for ulid::Ulid {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ulid(*self)
    }
}

impl Project for IpAddr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(*self)
    }
}

impl Project for Ipv4Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(IpAddr::V4(*self))
    }
}

impl Project for Ipv6Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(IpAddr::V6(*self))
    }
}

impl Project for jiff::Timestamp {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Timestamp(*self)
    }
}

impl Project for jiff::civil::Date {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Date(*self)
    }
}

impl Project for jiff::civil::DateTime {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::DateTime(*self)
    }
}

impl Project for jiff::civil::Time {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Time(*self)
    }
}

impl Project for jiff::ZonedDateTime {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::ZonedDateTime(self.clone())
    }
}

impl Project for jiff::SignedDuration {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::SignedDuration(*self)
    }
}

impl Project for crate::time::ExactDuration {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Duration(Duration::from(*self))
    }
}

impl Project for Value {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Json(self.clone())
    }
}

impl Project for serde_json::Map<String, Value> {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Json(Value::Object(self.clone()))
    }
}

impl Project for serde_json::value::RawValue {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        if let Some(raw) = raw {
            return Decoded::Raw(raw);
        }
        serde_json::from_str::<Value>(self.get()).map_or_else(|_| Decoded::String(self.get().to_owned()), Decoded::Json)
    }
}

impl<T: Project> Project for Option<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        match self {
            Some(inner) => inner.project(raw, ctx),
            None => Decoded::Null,
        }
    }

    fn transform(&mut self) {
        if T::HAS_TRANSFORM
            && let Some(inner) = self
        {
            inner.transform();
        }
    }
}

impl<T: Project> Project for Sometimes<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        match self {
            Self::Missing => Decoded::Missing,
            Self::Present(inner) => inner.project(raw, ctx),
        }
    }

    fn transform(&mut self) {
        if T::HAS_TRANSFORM
            && let Self::Present(inner) = self
        {
            inner.transform();
        }
    }
}

impl<T: Project + ?Sized> Project for Box<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        (**self).project(raw, ctx)
    }

    fn transform(&mut self) {
        if T::HAS_TRANSFORM {
            (**self).transform();
        }
    }
}

fn project_seq<'a, T: 'a>(
    items: impl Iterator<Item = &'a T>,
    raw: Option<&'a InputValue>,
    mut project_item: impl FnMut(&'a T, Option<&'a InputValue>) -> Decoded<'a>,
) -> Decoded<'a> {
    let raw_entries = raw.and_then(sorted_list_entries);
    let mut projected = Vec::new();
    for (index, item) in items.enumerate() {
        let entry_raw = raw_entries
            .as_ref()
            .and_then(|entries| entries.get(index))
            .map(|(_, v)| *v);
        projected.push(project_item(item, entry_raw));
    }
    Decoded::List(projected)
}

impl<T: Project> Project for Vec<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_seq(self.iter(), raw, |item, r| item.project(r, ctx))
    }

    fn transform(&mut self) {
        if !T::HAS_TRANSFORM {
            return;
        }
        for item in self {
            item.transform();
        }
    }
}

/// Projects a set with one item per submitted entry, in submission order, so each entry's rules
/// see the stored item it decoded into. Decoding the entry again and looking it up with `get` keeps
/// this linear in the number of entries. Without input, such as for a default, the items are the
/// stored ones.
fn project_set<'a, T: Project + DeserializeOwned + 'a>(
    len: usize,
    stored: impl Iterator<Item = &'a T>,
    get: impl Fn(&T) -> Option<&'a T>,
    raw: Option<&'a InputValue>,
    ctx: &ProjectContext,
    mut project_item: impl FnMut(&'a T, Option<&'a InputValue>) -> Decoded<'a>,
) -> Decoded<'a> {
    let items = match raw.and_then(sorted_list_entries) {
        Some(entries) => entries
            .into_iter()
            .map(|(_, entry)| {
                let transformed_entry = ctx.text_transform.map(|t| transform_input_value(entry, t));
                let lookup_entry = transformed_entry.as_ref().unwrap_or(entry);
                typed::deserialize_value::<T>(lookup_entry)
                    .ok()
                    .and_then(|mut item| {
                        if T::HAS_TRANSFORM {
                            item.transform();
                        }
                        get(&item)
                    })
                    .map_or(Decoded::Missing, |item| project_item(item, Some(entry)))
            })
            .collect(),
        None => stored.map(|item| project_item(item, None)).collect(),
    };
    Decoded::Set(DecodedSet { len, items })
}

impl<T: Project + DeserializeOwned + Eq + Hash, S: BuildHasher> Project for HashSet<T, S> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            ctx,
            |item, r| item.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !T::HAS_TRANSFORM {
            return;
        }
        let items: Vec<T> = self
            .drain()
            .map(|mut item| {
                item.transform();
                item
            })
            .collect();
        self.extend(items);
    }
}

impl<T: Project + DeserializeOwned + Ord> Project for BTreeSet<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            ctx,
            |item, r| item.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !T::HAS_TRANSFORM {
            return;
        }
        let items: Vec<T> = std::mem::take(self)
            .into_iter()
            .map(|mut item| {
                item.transform();
                item
            })
            .collect();
        self.extend(items);
    }
}

impl<T: Project + DeserializeOwned + Eq + Hash, S: BuildHasher> Project for IndexSet<T, S> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(
            self.len(),
            self.iter(),
            |item| self.get(item),
            raw,
            ctx,
            |item, r| item.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !T::HAS_TRANSFORM {
            return;
        }
        let items: Vec<T> = self
            .drain(..)
            .map(|mut item| {
                item.transform();
                item
            })
            .collect();
        self.extend(items);
    }
}

/// Projects a map keyed by the submitted keys that decode to one of its keys, in submitted order,
/// or by its own keys for a default. Two submitted keys that decode to the same key (`1` and `01`)
/// mark the map as having colliding keys.
fn project_map<'a, K: Project + DeserializeOwned + 'a, V: 'a>(
    len: usize,
    iter: impl Iterator<Item = (&'a K, &'a V)>,
    get: impl Fn(&K) -> Option<(&'a K, &'a V)>,
    raw: Option<&'a InputValue>,
    mut project_val: impl FnMut(&'a V, Option<&'a InputValue>) -> Decoded<'a>,
) -> Decoded<'a> {
    let ctx = ProjectContext::new(false);
    let Some(InputValue::Object(raw_map)) = raw else {
        let entries = iter
            .map(|(k_ref, v_ref)| {
                let key = k_ref.project(None, &ctx);
                let key_str = key.numeric_or_text().map(Cow::into_owned).unwrap_or_default();
                let value = project_val(v_ref, None);
                (key_str, key, value)
            })
            .collect();
        return Decoded::Map(DecodedMap {
            len,
            entries,
            has_colliding_keys: false,
        });
    };
    let mut entries = Vec::with_capacity(raw_map.len());
    for (raw_key, raw_val) in raw_map {
        if let Ok(decoded_key) = typed::deserialize_key::<K>(raw_key)
            && let Some((k_ref, v_ref)) = get(&decoded_key)
        {
            let value = project_val(v_ref, Some(raw_val));
            entries.push((raw_key.clone(), k_ref.project(None, &ctx), value));
        }
    }
    Decoded::Map(DecodedMap {
        len,
        has_colliding_keys: entries.len() > len,
        entries,
    })
}

impl<K: Project + DeserializeOwned + Eq + Hash, V: Project, S: BuildHasher> Project for HashMap<K, V, S> {
    const HAS_TRANSFORM: bool = V::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_map(
            self.len(),
            self.iter(),
            |k| self.get_key_value(k),
            raw,
            |v, r| v.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !V::HAS_TRANSFORM {
            return;
        }
        for value in self.values_mut() {
            value.transform();
        }
    }
}

impl<K: Project + DeserializeOwned + Ord, V: Project> Project for BTreeMap<K, V> {
    const HAS_TRANSFORM: bool = V::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_map(
            self.len(),
            self.iter(),
            |k| self.get_key_value(k),
            raw,
            |v, r| v.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !V::HAS_TRANSFORM {
            return;
        }
        for value in self.values_mut() {
            value.transform();
        }
    }
}

impl<K: Project + DeserializeOwned + Eq + Hash, V: Project, S: BuildHasher> Project for IndexMap<K, V, S> {
    const HAS_TRANSFORM: bool = V::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_map(
            self.len(),
            self.iter(),
            |k| self.get_key_value(k),
            raw,
            |v, r| v.project(r, ctx),
        )
    }

    fn transform(&mut self) {
        if !V::HAS_TRANSFORM {
            return;
        }
        for value in self.values_mut() {
            value.transform();
        }
    }
}

/// Projects a `db::Json` value as the JSON it serializes to, so rules compare it as a JSON value.
pub fn project_json<T: serde::Serialize>(value: &T) -> Decoded<'static> {
    serde_json::to_value(value).map_or(Decoded::Missing, Decoded::Json)
}

/// Projects a fieldless enum as the text it serializes to, so rules see the variant's canonical name
/// whichever serde `alias` the request used.
pub fn project_enum<T: serde::Serialize>(value: &T) -> Decoded<'static> {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => Decoded::String(name),
        _ => Decoded::Missing,
    }
}

/// The confirmation check for a field with `#[validate(confirmed)]`: decodes `<name>_confirmation`
/// as the field's own type and compares the two decoded values.
pub fn project_confirm<T: Project + DeserializeOwned + Sync + 'static>(value: &T) -> Option<Box<dyn ConfirmOps + '_>> {
    Some(Box::new(ProjectConfirm(value)))
}

/// The confirmation check for a transformed field with `#[validate(confirmed)]`: decodes
/// `<name>_confirmation`, applies the same [`TextTransform`], and compares the two values.
pub fn project_confirm_transformed<T: Project + TransformText + DeserializeOwned + Sync + 'static>(
    value: &T,
    transform: TextTransform,
) -> Option<Box<dyn ConfirmOps + '_>> {
    Some(Box::new(ProjectConfirmTransformed(value, transform)))
}

/// Builder used by `#[derive(Validate)]` to construct a [`Decoded::Struct`] without exposing `indexmap`.
pub struct DecodedStructBuilder<'a> {
    rules: fn() -> Rules,
    fields: IndexMap<&'static str, DecodedField<'a>>,
}

impl fmt::Debug for DecodedStructBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedStructBuilder")
            .field("fields", &self.fields)
            .finish()
    }
}

impl<'a> DecodedStructBuilder<'a> {
    pub fn new(rules: fn() -> Rules, capacity: usize) -> Self {
        Self {
            rules,
            fields: IndexMap::with_capacity(capacity),
        }
    }

    pub fn field(
        &mut self,
        name: &'static str,
        value: Decoded<'a>,
        is_sometimes: bool,
        is_option: bool,
        confirm: Option<Box<dyn ConfirmOps + 'a>>,
    ) {
        self.fields.insert(
            name,
            DecodedField {
                value,
                is_sometimes,
                is_option,
                confirm,
            },
        );
    }

    pub fn finish(self) -> Decoded<'a> {
        Decoded::Struct(DecodedStruct {
            rules: self.rules,
            fields: self.fields,
        })
    }
}
