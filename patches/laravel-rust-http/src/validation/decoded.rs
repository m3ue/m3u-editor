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
use crate::http::input::{InputKind, InputNumber, InputObject, InputValue};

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
    match value.kind() {
        InputKind::String(text) => InputValue::from_owned_string(transform.apply(text)),
        InputKind::Array(items) => InputValue::array(
            items
                .iter()
                .map(|item| transform_input_value(item, transform))
                .collect(),
        ),
        InputKind::Object(object) => InputValue::object(
            object
                .iter()
                .map(|(k, v)| (k.clone(), transform_input_value(v, transform)))
                .collect(),
        ),
        _ => value.clone(),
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

/// Unaligned 128-bit integer storage so [`Decoded`] keeps 8-byte alignment and fits in 24 bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PackedI128([u8; 16]);

impl PackedI128 {
    pub(crate) const fn new(value: i128) -> Self {
        Self(value.to_ne_bytes())
    }

    pub(crate) const fn get(self) -> i128 {
        i128::from_ne_bytes(self.0)
    }
}

impl fmt::Debug for PackedI128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
}

impl fmt::Display for PackedI128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.get(), f)
    }
}

/// Unaligned unsigned 128-bit integer storage so [`Decoded`] keeps 8-byte alignment and fits in 24 bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PackedU128([u8; 16]);

impl PackedU128 {
    pub(crate) const fn new(value: u128) -> Self {
        Self(value.to_ne_bytes())
    }

    pub(crate) const fn get(self) -> u128 {
        u128::from_ne_bytes(self.0)
    }
}

impl fmt::Debug for PackedU128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
}

impl fmt::Display for PackedU128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.get(), f)
    }
}

/// A live view of a decoded Rust value (or raw [`InputValue`] in standalone `Rules::validate`).
pub enum Decoded<'a> {
    Missing,
    Null,
    Bool(bool),
    Int(PackedI128),
    UInt(PackedU128),
    F32(f32),
    F64(f64),
    Decimal(Box<crate::numeric::Decimal>),
    String(Box<str>),
    Uuid(uuid::Uuid),
    Ulid(Box<crate::str::Ulid>),
    Ip(Box<IpAddr>),
    Timestamp(jiff::Timestamp),
    Date(jiff::civil::Date),
    DateTime(jiff::civil::DateTime),
    Time(jiff::civil::Time),
    ZonedDateTime(Box<jiff::ZonedDateTime>),
    SignedDuration(jiff::SignedDuration),
    Duration(Duration),
    File(UploadedFile),
    Json(Box<Value>),
    Struct(Box<DecodedStruct<'a>>),
    List(Box<[Decoded<'a>]>),
    Set(Box<DecodedSet<'a>>),
    Map(Box<DecodedMap<'a>>),
    /// Untyped input, compared as strict JSON (for [`Rules`] without a struct).
    Raw(&'a InputValue),
}

const _: () = assert!(std::mem::size_of::<Decoded<'_>>() == 24);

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
    /// `(submitted_position, item_index)` pairs to walk in submission order: the first submitted
    /// occurrence of each stored item, plus every entry that failed to decode (`Decoded::Missing`).
    pub(crate) walk: Vec<(usize, usize)>,
    pub has_colliding_items: bool,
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
            Self::Missing | Self::Null => InputValue::null(),
            Self::Bool(b) => InputValue::bool(*b),
            Self::Int(n) => InputValue::number(InputNumber::from(n.get())),
            Self::UInt(n) => InputValue::number(InputNumber::from(n.get())),
            Self::F32(n) => InputNumber::from_f64(f64::from(*n))
                .map_or_else(|| InputValue::from_owned_string(n.to_string()), InputValue::number),
            Self::F64(n) => InputNumber::from_f64(*n)
                .map_or_else(|| InputValue::from_owned_string(n.to_string()), InputValue::number),
            Self::Decimal(d) => InputValue::from_owned_string(d.to_string()),
            Self::String(s) => InputValue::string(s),
            Self::Uuid(u) => InputValue::from_owned_string(u.to_string()),
            Self::Ulid(u) => InputValue::from_owned_string(u.to_string()),
            Self::Ip(ip) => InputValue::from_owned_string(ip.to_string()),
            Self::Timestamp(t) => InputValue::from_owned_string(t.to_string()),
            Self::Date(d) => InputValue::from_owned_string(d.to_string()),
            Self::DateTime(dt) => InputValue::from_owned_string(dt.to_string()),
            Self::Time(t) => InputValue::from_owned_string(t.to_string()),
            Self::ZonedDateTime(z) => InputValue::from_owned_string(z.to_string()),
            Self::SignedDuration(d) => InputValue::from_owned_string(d.to_string()),
            Self::Duration(d) => InputValue::from_owned_string(format!("{d:?}")),
            Self::File(f) => InputValue::file(f.clone()),
            Self::Json(v) => InputValue::from((**v).clone()),
            Self::Struct(_) => InputValue::object(self.to_input_object()),
            Self::List(items) => InputValue::array(items.iter().map(Self::to_input_value).collect()),
            Self::Set(set) => InputValue::array(set.items.iter().map(Self::to_input_value).collect()),
            Self::Map(map) => InputValue::object(
                map.entries
                    .iter()
                    .map(|(k, _, v)| (k.clone(), v.to_input_value()))
                    .collect(),
            ),
            Self::Raw(raw) => (*raw).clone(),
        }
    }

    pub(crate) fn is_null(&self) -> bool {
        match self {
            Self::Null => true,
            Self::Json(v) => v.is_null(),
            Self::Raw(v) => v.is_null(),
            _ => false,
        }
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
            Self::Json(value) => match value.as_ref() {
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
            Self::Json(value) => value.as_str(),
            Self::Raw(value) => value.as_str(),
            _ => None,
        }
    }

    pub(crate) fn is_string_like(&self) -> bool {
        match self {
            Self::String(_)
            | Self::Uuid(_)
            | Self::Ulid(_)
            | Self::Ip(_)
            | Self::Timestamp(_)
            | Self::Date(_)
            | Self::DateTime(_)
            | Self::Time(_)
            | Self::ZonedDateTime(_)
            | Self::SignedDuration(_) => true,
            Self::Json(v) => v.is_string(),
            Self::Raw(v) => v.is_string(),
            _ => false,
        }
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
            Self::Json(value) => value.as_str().map(Cow::Borrowed),
            Self::Raw(value) => value.as_str().map(Cow::Borrowed),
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
            Self::Json(value) => match value.as_ref() {
                Value::Number(n) => Some(Cow::Owned(if n.is_f64() {
                    super::messages::float_text(n.as_f64()?)
                } else {
                    n.to_string()
                })),
                _ => self.text_representation(),
            },
            Self::Raw(value) => match value.kind() {
                InputKind::Number(n) => Some(Cow::Owned(if n.is_f64() {
                    super::messages::float_text(n.as_f64()?)
                } else {
                    n.to_string()
                })),
                _ => self.text_representation(),
            },
            other => other.text_representation(),
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(n) if n.get() == 1 => Some(true),
            Self::UInt(n) if n.get() == 1 => Some(true),
            Self::Int(n) if n.get() == 0 => Some(false),
            Self::UInt(n) if n.get() == 0 => Some(false),
            Self::String(text) => parse_bool_str(text),
            Self::Json(value) => parse_bool(&InputValue::from((**value).clone())),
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
            Self::Json(value) => match value.as_ref() {
                Value::Number(n) => RuleDecimal::parse(&n.to_string()),
                Value::String(text) => RuleDecimal::parse(text),
                _ => None,
            },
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
            Self::String(s) => s.to_string(),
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
            Self::Json(v) => super::messages::display_value(&InputValue::from((**v).clone())),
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
            Self::String(actual) => actual.as_ref() == expected,
            Self::Uuid(actual) => uuid::Uuid::try_parse(expected).ok() == Some(*actual),
            Self::Ulid(actual) => expected.parse::<crate::str::Ulid>().ok().as_ref() == Some(actual.as_ref()),
            Self::Ip(actual) => expected.parse::<IpAddr>().ok().as_ref() == Some(actual.as_ref()),
            Self::Timestamp(actual) => expected.parse::<jiff::Timestamp>().ok() == Some(*actual),
            Self::Date(actual) => expected.parse::<jiff::civil::Date>().ok() == Some(*actual),
            Self::DateTime(actual) => expected.parse::<jiff::civil::DateTime>().ok() == Some(*actual),
            Self::Time(actual) => expected.parse::<jiff::civil::Time>().ok() == Some(*actual),
            Self::ZonedDateTime(actual) => {
                expected.parse::<jiff::ZonedDateTime>().ok().as_ref() == Some(actual.as_ref())
            }
            Self::SignedDuration(actual) => expected.parse::<jiff::SignedDuration>().ok() == Some(*actual),
            Self::Raw(raw) => super::text::raw_scalar_text(raw).is_some_and(|text| text == expected),
            Self::Json(value) => {
                let input = InputValue::from((**value).clone());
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
            let raw = InputValue::from((**json).clone());
            return raw_matches_condition(&raw, expected);
        }

        match expected.kind() {
            InputKind::Null => self.is_null() || self.is_missing(),
            InputKind::Bool(exp) => self.as_bool() == Some(exp),
            InputKind::Number(exp) => match self {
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
            InputKind::String(exp) => match self {
                Self::String(actual) => actual.as_ref() == exp,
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
            InputKind::File(exp) => matches!(self, Self::File(actual) if actual.same(exp)),
            InputKind::Array(exp_items) => match self {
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
            InputKind::Object(exp_map) => match self {
                Self::Duration(actual) => expected.deserialize::<Duration>().ok() == Some(*actual),
                Self::Struct(s) => {
                    let null = InputValue::null();
                    for (name, field) in &s.fields {
                        let exp_val = exp_map.get(*name).unwrap_or(&null);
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
            Self::Json(json) => raw_strict_eq(&InputValue::from((**json).clone()), expected),
            Self::String(actual) => expected.as_str() == Some(actual.as_ref()),
            other => other.matches_condition(expected),
        }
    }

    pub(crate) fn matches_confirmation(&self, confirmation: &InputValue) -> bool {
        match self {
            Self::Raw(raw) => raw_strict_eq(raw, confirmation),
            Self::Json(json) => raw_strict_eq(&InputValue::from((**json).clone()), confirmation),
            Self::String(actual) => confirmation.as_str() == Some(actual.as_ref()),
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
    match expected.kind() {
        InputKind::Bool(expected) => parse_bool(actual) == Some(expected),
        InputKind::Number(expected) => RuleDecimal::parse(expected.as_str())
            .is_some_and(|expected| RuleDecimal::from_value(Some(actual)).as_ref() == Some(&expected)),
        InputKind::Null => actual.is_null(),
        InputKind::String(expected) => actual.as_str() == Some(expected),
        InputKind::File(_) | InputKind::Array(_) | InputKind::Object(_) => raw_strict_eq(actual, expected),
    }
}

pub(crate) fn raw_strict_eq(left: &InputValue, right: &InputValue) -> bool {
    match (left.kind(), right.kind()) {
        (InputKind::Null, InputKind::Null) => true,
        (InputKind::Bool(a), InputKind::Bool(b)) => a == b,
        (InputKind::Number(a), InputKind::Number(b)) => super::numeric::same_number(a, b),
        (InputKind::String(a), InputKind::String(b)) => a == b,
        (InputKind::File(a), InputKind::File(b)) => a.same(b),
        (InputKind::Array(a), InputKind::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(l, r)| raw_strict_eq(l, r))
        }
        (InputKind::Object(a), InputKind::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, lv)| b.get(k).is_some_and(|rv| raw_strict_eq(lv, rv)))
        }
        _ => false,
    }
}

fn hash_raw_input<H: Hasher>(value: &InputValue, state: &mut H) {
    match value.kind() {
        InputKind::Null => 0_u8.hash(state),
        InputKind::Bool(b) => {
            1_u8.hash(state);
            b.hash(state);
        }
        InputKind::Number(n) => {
            2_u8.hash(state);
            n.is_f64().hash(state);
            if let Some(d) = RuleDecimal::parse(n.as_str()) {
                d.hash(state);
            } else {
                n.as_str().hash(state);
            }
        }
        InputKind::String(s) => {
            3_u8.hash(state);
            s.hash(state);
        }
        InputKind::File(f) => {
            4_u8.hash(state);
            f.size().hash(state);
            f.client_name().hash(state);
        }
        InputKind::Array(items) => {
            5_u8.hash(state);
            items.len().hash(state);
            for item in items {
                hash_raw_input(item, state);
            }
        }
        InputKind::Object(map) => {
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
            (Self::Missing, Self::Missing) | (Self::Null, Self::Null) => true,
            (Self::Null, Self::Raw(v)) | (Self::Raw(v), Self::Null) => v.is_null(),
            (Self::Null, Self::Json(v)) | (Self::Json(v), Self::Null) => v.is_null(),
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
            (Self::Json(a), Self::Json(b)) => {
                raw_strict_eq(&InputValue::from((**a).clone()), &InputValue::from((**b).clone()))
            }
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
                if a.len != b.len {
                    return false;
                }
                let left: HashSet<&Decoded<'_>> = a.items.iter().collect();
                let right: HashSet<&Decoded<'_>> = b.items.iter().collect();
                left == right
            }
            (Self::Map(a), Self::Map(b)) => {
                if a.len != b.len {
                    return false;
                }
                let left: HashSet<(&Decoded<'_>, &Decoded<'_>)> = a.entries.iter().map(|(_, k, v)| (k, v)).collect();
                let right: HashSet<(&Decoded<'_>, &Decoded<'_>)> = b.entries.iter().map(|(_, k, v)| (k, v)).collect();
                left == right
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
                hash_raw_input(&InputValue::from((**v).clone()), state);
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
                    Decoded::Int(PackedI128::new(i128::from(*self)))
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
                    Decoded::UInt(PackedU128::new(u128::from(*self)))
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
                    Decoded::Int(PackedI128::new(i128::from(self.get())))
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
                    Decoded::UInt(PackedU128::new(u128::from(self.get())))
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
        Decoded::Int(PackedI128::new(*self as i128))
    }
}

impl Project for usize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(PackedU128::new(*self as u128))
    }
}

impl Project for NonZeroIsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Int(PackedI128::new(self.get() as i128))
    }
}

impl Project for NonZeroUsize {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::UInt(PackedU128::new(self.get() as u128))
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
        Decoded::Decimal(Box::new(self.clone()))
    }
}

impl Project for String {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.as_str().into())
    }
}

impl Project for char {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.to_string().into_boxed_str())
    }
}

impl Project for crate::hash::Password {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::String(self.as_str().into())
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

impl Project for crate::str::Ulid {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ulid(Box::new(*self))
    }
}

impl Project for IpAddr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(Box::new(*self))
    }
}

impl Project for Ipv4Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(Box::new(IpAddr::V4(*self)))
    }
}

impl Project for Ipv6Addr {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Ip(Box::new(IpAddr::V6(*self)))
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
        Decoded::ZonedDateTime(Box::new(self.clone()))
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
        Decoded::Json(Box::new(self.clone()))
    }
}

impl Project for serde_json::Map<String, Value> {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        Decoded::Json(Box::new(Value::Object(self.clone())))
    }
}

impl Project for serde_json::value::RawValue {
    fn project<'a>(&'a self, raw: Option<&'a InputValue>, _: &ProjectContext) -> Decoded<'a> {
        if let Some(raw) = raw {
            return Decoded::Raw(raw);
        }
        serde_json::from_str::<Value>(self.get())
            .map_or_else(|_| Decoded::String(self.get().into()), |v| Decoded::Json(Box::new(v)))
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

impl<T: Project> Project for Vec<T> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        let mut projected = Vec::with_capacity(self.len());
        if let Some(slice) = raw.and_then(InputValue::as_array) {
            for (index, item) in self.iter().enumerate() {
                projected.push(item.project(slice.get(index), ctx));
            }
        } else {
            let entries = raw.and_then(sorted_list_entries).unwrap_or_default();
            for (index, item) in self.iter().enumerate() {
                projected.push(item.project(entries.get(index).map(|(_, value)| *value), ctx));
            }
        }
        Decoded::List(projected.into_boxed_slice())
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

/// Projects each distinct stored item once from its first submitted entry, plus a shared
/// [`Decoded::Missing`] slot for entries that failed to decode. Rejects sets where distinct
/// pre-transform entries merge during `transform` / `transform_text`.
fn project_set<'a, T: Project + DeserializeOwned + Eq + 'a>(
    stored: impl ExactSizeIterator<Item = &'a T>,
    get: impl Fn(&T) -> Option<&'a T>,
    raw: Option<&'a InputValue>,
    ctx: &ProjectContext,
) -> Decoded<'a> {
    let len = stored.len();
    let entries: Vec<&'a InputValue> = if let Some(items) = raw.and_then(InputValue::as_array) {
        items.iter().collect()
    } else if let Some(list) = raw.and_then(sorted_list_entries) {
        list.into_iter().map(|(_, entry)| entry).collect()
    } else {
        return Decoded::Set(Box::new(DecodedSet {
            len,
            items: stored.map(|item| item.project(None, ctx)).collect(),
            walk: Vec::new(),
            has_colliding_items: false,
        }));
    };

    let cap = len.min(entries.len());
    let mut matched: Vec<(usize, Option<(&'a T, &'a InputValue)>)> = Vec::with_capacity(cap);
    let mut seen: HashMap<*const T, (&'a InputValue, Option<Option<T>>)> = HashMap::with_capacity(cap);

    for (pos, &entry) in entries.iter().enumerate() {
        let transformed = ctx.text_transform.map(|t| transform_input_value(entry, t));
        let stored_item = transformed
            .as_ref()
            .unwrap_or(entry)
            .deserialize::<T>()
            .ok()
            .and_then(|mut item| {
                if T::HAS_TRANSFORM {
                    item.transform();
                }
                get(&item)
            });

        match stored_item {
            Some(item) => match seen.entry(std::ptr::from_ref(item)) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    matched.push((pos, Some((item, entry))));
                    slot.insert((entry, None));
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let check_collision =
                        T::HAS_TRANSFORM || (ctx.text_transform.is_some() && entry.as_str().is_none());
                    if check_collision {
                        let (first_entry, cached_first) = slot.get_mut();
                        let first_pre = cached_first.get_or_insert_with(|| first_entry.deserialize::<T>().ok());
                        let current_pre = entry.deserialize::<T>().ok();
                        if let (Some(first), Some(current)) = (first_pre.as_ref(), current_pre.as_ref())
                            && first != current
                        {
                            drop(seen);
                            return Decoded::Set(Box::new(DecodedSet {
                                len,
                                items: stored.map(|item| item.project(None, ctx)).collect(),
                                walk: Vec::new(),
                                has_colliding_items: true,
                            }));
                        }
                    }
                }
            },
            None => matched.push((pos, None)),
        }
    }
    drop(seen);

    let mut items = Vec::with_capacity(cap);
    let mut walk = Vec::with_capacity(matched.len());
    let mut missing_index: Option<usize> = None;
    for (pos, matched_item) in matched {
        let idx = match matched_item {
            Some((item, entry)) => {
                let idx = items.len();
                items.push(item.project(Some(entry), ctx));
                idx
            }
            None => *missing_index.get_or_insert_with(|| {
                let idx = items.len();
                items.push(Decoded::Missing);
                idx
            }),
        };
        walk.push((pos, idx));
    }

    Decoded::Set(Box::new(DecodedSet {
        len,
        items,
        walk,
        has_colliding_items: false,
    }))
}

impl<T: Project + DeserializeOwned + Eq + Hash, S: BuildHasher> Project for HashSet<T, S> {
    const HAS_TRANSFORM: bool = T::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_set(self.iter(), |item| self.get(item), raw, ctx)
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
        project_set(self.iter(), |item| self.get(item), raw, ctx)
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
        project_set(self.iter(), |item| self.get(item), raw, ctx)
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

fn project_stored_map<'a, K: Project + 'a, V: Project + 'a>(
    iter: impl Iterator<Item = (&'a K, &'a V)>,
    ctx: &ProjectContext,
) -> Vec<(String, Decoded<'a>, Decoded<'a>)> {
    let key_ctx = ProjectContext::new(false);
    iter.map(|(k_ref, v_ref)| {
        let key = k_ref.project(None, &key_ctx);
        let key_str = key.numeric_or_text().map(Cow::into_owned).unwrap_or_default();
        let value = v_ref.project(None, ctx);
        (key_str, key, value)
    })
    .collect()
}

/// Projects a map keyed by the submitted keys that decode to one of its keys, in submitted order,
/// or by its own keys for a default. Two submitted keys that decode to the same key (`1` and `01`)
/// mark the map as having colliding keys before any stored value is projected more than once.
fn project_map<'a, K: Project + DeserializeOwned + 'a, V: Project + 'a>(
    iter: impl ExactSizeIterator<Item = (&'a K, &'a V)>,
    get: impl Fn(&K) -> Option<(&'a K, &'a V)>,
    raw: Option<&'a InputValue>,
    ctx: &ProjectContext,
) -> Decoded<'a> {
    let len = iter.len();
    let Some(raw_map) = raw.and_then(InputValue::as_object) else {
        return Decoded::Map(Box::new(DecodedMap {
            len,
            entries: project_stored_map(iter, ctx),
            has_colliding_keys: false,
        }));
    };
    let cap = len.min(raw_map.len());
    let mut seen: HashSet<*const K> = HashSet::with_capacity(cap);
    let mut matched = Vec::with_capacity(cap);
    for (raw_key, raw_val) in raw_map {
        if let Ok(decoded_key) = typed::deserialize_key::<K>(raw_key)
            && let Some((k_ref, v_ref)) = get(&decoded_key)
        {
            if !seen.insert(std::ptr::from_ref(k_ref)) {
                return Decoded::Map(Box::new(DecodedMap {
                    len,
                    entries: project_stored_map(iter, ctx),
                    has_colliding_keys: true,
                }));
            }
            matched.push((raw_key, k_ref, v_ref, raw_val));
        }
    }
    let key_ctx = ProjectContext::new(false);
    let entries = matched
        .into_iter()
        .map(|(raw_key, k_ref, v_ref, raw_val)| {
            let value = v_ref.project(Some(raw_val), ctx);
            (raw_key.clone(), k_ref.project(None, &key_ctx), value)
        })
        .collect();
    Decoded::Map(Box::new(DecodedMap {
        len,
        entries,
        has_colliding_keys: false,
    }))
}

impl<K: Project + DeserializeOwned + Eq + Hash, V: Project, S: BuildHasher> Project for HashMap<K, V, S> {
    const HAS_TRANSFORM: bool = V::HAS_TRANSFORM;

    fn project<'a>(&'a self, raw: Option<&'a InputValue>, ctx: &ProjectContext) -> Decoded<'a> {
        project_map(self.iter(), |k| self.get_key_value(k), raw, ctx)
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
        project_map(self.iter(), |k| self.get_key_value(k), raw, ctx)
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
        project_map(self.iter(), |k| self.get_key_value(k), raw, ctx)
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
    serde_json::to_value(value).map_or(Decoded::Missing, |v| Decoded::Json(Box::new(v)))
}

/// Projects a fieldless enum as the text it serializes to, so rules see the variant's canonical name
/// whichever serde `alias` the request used.
pub fn project_enum<T: serde::Serialize>(value: &T) -> Decoded<'static> {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => Decoded::String(name.into_boxed_str()),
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
        Decoded::Struct(Box::new(DecodedStruct {
            rules: self.rules,
            fields: self.fields,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde::Deserialize;

    use super::*;

    struct CountedValue {
        text: &'static str,
        projections: Arc<AtomicUsize>,
    }

    impl Project for CountedValue {
        fn project<'a>(&'a self, _raw: Option<&'a InputValue>, _ctx: &ProjectContext) -> Decoded<'a> {
            self.projections.fetch_add(1, Ordering::Relaxed);
            Decoded::String(self.text.into())
        }
    }

    thread_local! {
        static SET_PROJECTIONS: Cell<usize> = const { Cell::new(0) };
    }

    #[derive(Debug, Deserialize)]
    struct KeyedItem {
        code: String,
        payload: String,
    }

    impl PartialEq for KeyedItem {
        fn eq(&self, other: &Self) -> bool {
            self.code == other.code
        }
    }
    impl Eq for KeyedItem {}
    impl PartialOrd for KeyedItem {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for KeyedItem {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.code.cmp(&other.code)
        }
    }
    impl Hash for KeyedItem {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.code.hash(state);
        }
    }

    impl Project for KeyedItem {
        const HAS_TRANSFORM: bool = true;

        fn project<'a>(&'a self, _raw: Option<&'a InputValue>, _ctx: &ProjectContext) -> Decoded<'a> {
            SET_PROJECTIONS.with(|count| count.set(count.get() + 1));
            Decoded::String(self.payload.as_str().into())
        }

        fn transform(&mut self) {
            self.code = self.code.to_lowercase();
        }
    }

    fn decoded_hash(value: &Decoded<'_>) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    fn item_obj(code: &str, payload: &str) -> InputValue {
        InputValue::object(InputObject::from_iter([
            ("code".to_owned(), InputValue::string(code)),
            ("payload".to_owned(), InputValue::string(payload)),
        ]))
    }

    #[test]
    fn project_map_projects_stored_values_once_and_detects_collisions() {
        let ctx = ProjectContext::new(false);
        let u1_lower = "550e8400-e29b-41d4-a716-446655440000";
        let u1_upper = "550E8400-E29B-41D4-A716-446655440000";
        let u2 = "660e8400-e29b-41d4-a716-446655440000";

        let calls = Arc::new(AtomicUsize::new(0));
        let map = HashMap::from([
            (
                u1_lower.parse::<uuid::Uuid>().unwrap(),
                CountedValue {
                    text: "first",
                    projections: Arc::clone(&calls),
                },
            ),
            (
                u2.parse::<uuid::Uuid>().unwrap(),
                CountedValue {
                    text: "second",
                    projections: Arc::clone(&calls),
                },
            ),
        ]);

        // Preserves submitted order when keys don't collide.
        let ordered = InputValue::object(InputObject::from_iter([
            (u2.to_owned(), InputValue::string("second")),
            (u1_upper.to_owned(), InputValue::string("first")),
        ]));
        let Decoded::Map(projected) = map.project(Some(&ordered), &ctx) else {
            panic!("expected Decoded::Map");
        };
        assert!(!projected.has_colliding_keys);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let keys: Vec<&str> = projected.entries.iter().map(|(k, _, _)| k.as_str()).collect();
        assert_eq!(keys, vec![u2, u1_upper]);

        // Colliding keys alongside an invalid key still detect the collision and project once.
        calls.store(0, Ordering::Relaxed);
        let mixed = InputValue::object(InputObject::from_iter([
            ("not-a-uuid".to_owned(), InputValue::string("bad")),
            (u1_lower.to_owned(), InputValue::string("a")),
            (u1_upper.to_owned(), InputValue::string("b")),
        ]));
        let Decoded::Map(projected) = map.project(Some(&mixed), &ctx) else {
            panic!("expected Decoded::Map");
        };
        assert!(projected.has_colliding_keys);
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        // Many colliding decimal spellings project the single stored value exactly once.
        let dec_calls = Arc::new(AtomicUsize::new(0));
        let dec_map = HashMap::from([(
            "1".parse::<crate::numeric::Decimal>().unwrap(),
            CountedValue {
                text: "big",
                projections: Arc::clone(&dec_calls),
            },
        )]);
        let raw_dec = InputValue::object(
            (0..200)
                .map(|i| (format!("{}1", "0".repeat(i)), InputValue::string("x")))
                .collect(),
        );
        let projected = dec_map.project(Some(&raw_dec), &ctx);
        assert_eq!(dec_calls.load(Ordering::Relaxed), 1);
        let Decoded::Map(ref m) = projected else {
            panic!("expected Decoded::Map");
        };
        assert!(m.has_colliding_keys);
        let canonical = dec_map.project(None, &ctx);
        assert_eq!(projected, canonical);
        assert_eq!(decoded_hash(&projected), decoded_hash(&canonical));
    }

    #[test]
    fn project_set_projects_stored_items_once_and_flags_transform_merges() {
        let ctx = ProjectContext::new(false);

        // Identical pre-transform duplicates + invalid entries share one Missing slot and project once.
        let mut raw_entries = vec![item_obj("a", "kept")];
        raw_entries.extend((0..200).map(|_| item_obj("a", "discarded")));
        raw_entries.push(InputValue::string("invalid-1"));
        raw_entries.push(InputValue::string("invalid-2"));
        let raw = InputValue::array(raw_entries);

        let set: HashSet<KeyedItem> = HashSet::from([KeyedItem {
            code: "a".to_owned(),
            payload: "kept".to_owned(),
        }]);
        SET_PROJECTIONS.with(|c| c.set(0));
        let projected = set.project(Some(&raw), &ctx);
        assert_eq!(SET_PROJECTIONS.with(Cell::get), 1);
        let Decoded::Set(ref s) = projected else {
            panic!("expected Decoded::Set");
        };
        assert!(!s.has_colliding_items);
        assert_eq!(s.items, [Decoded::String("kept".into()), Decoded::Missing]);
        assert_eq!(s.walk, [(0, 0), (201, 1), (202, 1)]);

        // Equality is symmetric when one side has a failed entry and identical when clean.
        let canonical = set.project(None, &ctx);
        assert_ne!(canonical, projected);
        assert_ne!(projected, canonical);
        let clean_raw = InputValue::array(vec![item_obj("a", "kept"), item_obj("a", "x")]);
        let clean_dup = set.project(Some(&clean_raw), &ctx);
        assert_eq!(clean_dup, canonical);
        assert_eq!(decoded_hash(&clean_dup), decoded_hash(&canonical));

        // Distinct pre-transform entries ("a" vs "A") that merge during transform set has_colliding_items.
        let mut btree: BTreeSet<KeyedItem> = BTreeSet::from([
            KeyedItem {
                code: "a".to_owned(),
                payload: "safe".to_owned(),
            },
            KeyedItem {
                code: "A".to_owned(),
                payload: "invalid-winner".to_owned(),
            },
        ]);
        btree.transform();

        let mut colliding = vec![item_obj("a", "safe")];
        colliding.extend((0..200).map(|_| item_obj("A", "invalid-winner")));
        let colliding_raw = InputValue::array(colliding);
        SET_PROJECTIONS.with(|c| c.set(0));
        let projected_colliding = btree.project(Some(&colliding_raw), &ctx);
        assert_eq!(SET_PROJECTIONS.with(Cell::get), 1);
        let Decoded::Set(ref s) = projected_colliding else {
            panic!("expected Decoded::Set");
        };
        assert!(s.has_colliding_items);
        assert_eq!(s.items, [Decoded::String("invalid-winner".into())]);
        assert!(s.walk.is_empty());
    }
}
