use std::fmt::{self, Write as _};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use super::upload::UploadedFile;
use crate::error::Error;

/// A map of submitted request fields to their [`InputValue`]s, preserving insertion order.
pub type InputObject = IndexMap<String, InputValue>;

static EMPTY_OBJECT: LazyLock<InputObject> = LazyLock::new(InputObject::new);

/// Maximum byte length of a JSON number stored inline inside [`InputNumber`] without heap
/// allocation (22 bytes covers every `i64`, `u64`, and typical decimal/float literal).
const INLINE_NUMBER_LEN: usize = 22;

/// Maximum byte length of a UTF-8 string stored inline inside [`InputValue`] without heap
/// allocation.
const INLINE_STRING_LEN: usize = 22;

/// A JSON number submitted in request input, preserving its exact numeric text.
#[derive(Clone)]
pub struct InputNumber(NumberRepr);

#[derive(Clone)]
enum NumberRepr {
    Inline { len: u8, bytes: [u8; INLINE_NUMBER_LEN] },
    Heap(Box<serde_json::value::RawValue>),
}

fn inline_utf8(bytes: &[u8], len: u8) -> &str {
    std::str::from_utf8(&bytes[..usize::from(len)]).expect("inline bytes are valid UTF-8")
}

impl InputNumber {
    pub(crate) fn from_f64(value: f64) -> Option<Self> {
        serde_json::Number::from_f64(value).map(Self::from)
    }

    fn from_validated_str(text: &str) -> serde_json::Result<Self> {
        if text.len() <= INLINE_NUMBER_LEN {
            let mut bytes = [0u8; INLINE_NUMBER_LEN];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            #[expect(clippy::cast_possible_truncation, reason = "checked <= INLINE_NUMBER_LEN (22)")]
            return Ok(Self(NumberRepr::Inline {
                len: text.len() as u8,
                bytes,
            }));
        }
        Ok(Self(NumberRepr::Heap(serde_json::value::RawValue::from_string(
            text.to_owned(),
        )?)))
    }

    /// Returns the exact JSON text of this number, such as `12.00` or `1e400`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            NumberRepr::Inline { len, bytes } => inline_utf8(bytes, *len),
            NumberRepr::Heap(raw) => raw.get(),
        }
    }

    /// Returns this number as an `i64` if it is an integer in range.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        self.as_str().parse().ok()
    }

    /// Returns this number as a `u64` if it is an integer in range.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        self.as_str().parse().ok()
    }

    pub(crate) fn as_i128(&self) -> Option<i128> {
        self.as_str().parse().ok()
    }

    pub(crate) fn as_u128(&self) -> Option<u128> {
        self.as_str().parse().ok()
    }

    /// Returns this number as a finite `f64`, or `None` if it overflows.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        self.as_str().parse::<f64>().ok().filter(|float| float.is_finite())
    }

    /// Whether this number is written with a decimal point or exponent and fits in a finite `f64`.
    pub(crate) fn is_f64(&self) -> bool {
        self.as_str().bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E')) && self.as_f64().is_some()
    }

    pub(crate) fn to_json(&self) -> Value {
        let text = self.as_str();
        serde_json::from_str(text).map_or_else(|_| Value::String(text.to_owned()), Value::Number)
    }
}

impl fmt::Debug for InputNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("InputNumber").field(&self.as_str()).finish()
    }
}

impl fmt::Display for InputNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for InputNumber {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for InputNumber {}

impl Serialize for InputNumber {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            NumberRepr::Inline { .. } => {
                let raw: &serde_json::value::RawValue =
                    serde_json::from_str(self.as_str()).expect("InputNumber holds a valid JSON number");
                raw.serialize(serializer)
            }
            NumberRepr::Heap(raw) => raw.serialize(serializer),
        }
    }
}

impl From<serde_json::Number> for InputNumber {
    fn from(number: serde_json::Number) -> Self {
        Self::from_validated_str(&number.to_string()).expect("serde_json::Number formats as a valid JSON number")
    }
}

macro_rules! from_int_input_number {
    ($($kind:ty),+ $(,)?) => {
        $(
            impl From<$kind> for InputNumber {
                fn from(value: $kind) -> Self {
                    let mut buf = [0u8; 40];
                    let text = format_int(&mut buf, value);
                    Self::from_validated_str(text).expect("integers format as valid JSON numbers")
                }
            }
        )+
    };
}

fn format_int<T: fmt::Display>(buf: &mut [u8; 40], value: T) -> &str {
    struct SliceWriter<'a> {
        buf: &'a mut [u8],
        len: usize,
    }
    impl fmt::Write for SliceWriter<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let end = self.len + s.len();
            self.buf[self.len..end].copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }
    let mut writer = SliceWriter { buf, len: 0 };
    let _ = write!(writer, "{value}");
    let len = writer.len;
    std::str::from_utf8(&buf[..len]).expect("integer formatting is ASCII")
}

from_int_input_number!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

/// A submitted request value: a JSON or form value, or an [`UploadedFile`].
///
/// Validation rules and typed decoding read the same `InputValue` tree, so text fields and
/// uploaded files share one structure without separate path lookups.
///
/// ```
/// use laravel::validation::{Field, InputValue, RuleError, ValidationRule};
///
/// struct ValidCsv;
///
/// impl ValidationRule for ValidCsv {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         let Some(file) = field.value.and_then(InputValue::as_file) else {
///             return Err(field.reject("The :attribute field must be a CSV file."));
///         };
///
///         if file.client_extension() != Some("csv") {
///             return Err(field.reject("The :attribute file must have a .csv extension."));
///         }
///
///         Ok(())
///     }
/// }
/// ```
#[derive(Clone)]
pub struct InputValue(ValueRepr);

#[derive(Clone)]
enum ValueRepr {
    Null,
    Bool(bool),
    Number(InputNumber),
    InlineString { len: u8, bytes: [u8; INLINE_STRING_LEN] },
    HeapString(Box<str>),
    File(UploadedFile),
    Array(Box<[InputValue]>),
    EmptyObject,
    Object(Box<InputObject>),
}

const _: () = assert!(std::mem::size_of::<InputValue>() == 24);

/// Borrowed view of an [`InputValue`]'s variant, hiding inline vs heap storage details.
#[derive(Clone, Copy)]
pub(crate) enum InputKind<'a> {
    Null,
    Bool(bool),
    Number(&'a InputNumber),
    String(&'a str),
    File(&'a UploadedFile),
    Array(&'a [InputValue]),
    Object(&'a InputObject),
}

impl fmt::Debug for InputValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            InputKind::Null => f.write_str("Null"),
            InputKind::Bool(value) => f.debug_tuple("Bool").field(&value).finish(),
            InputKind::Number(number) => f.debug_tuple("Number").field(number).finish(),
            InputKind::String(text) => f.debug_tuple("String").field(&text).finish(),
            InputKind::File(file) => f.debug_tuple("File").field(file).finish(),
            InputKind::Array(items) => f.debug_tuple("Array").field(&items).finish(),
            InputKind::Object(object) => f.debug_tuple("Object").field(object).finish(),
        }
    }
}

impl InputValue {
    /// Creates a `null` input value.
    #[must_use]
    pub const fn null() -> Self {
        Self(ValueRepr::Null)
    }

    pub(crate) const fn bool(value: bool) -> Self {
        Self(ValueRepr::Bool(value))
    }

    pub(crate) const fn number(number: InputNumber) -> Self {
        Self(ValueRepr::Number(number))
    }

    pub(crate) fn string(text: &str) -> Self {
        if text.len() <= INLINE_STRING_LEN {
            let mut bytes = [0u8; INLINE_STRING_LEN];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            #[expect(clippy::cast_possible_truncation, reason = "checked <= INLINE_STRING_LEN (22)")]
            return Self(ValueRepr::InlineString {
                len: text.len() as u8,
                bytes,
            });
        }
        Self(ValueRepr::HeapString(text.into()))
    }

    pub(crate) fn from_owned_string(text: String) -> Self {
        if text.len() <= INLINE_STRING_LEN {
            return Self::string(&text);
        }
        Self(ValueRepr::HeapString(text.into_boxed_str()))
    }

    pub(crate) const fn file(file: UploadedFile) -> Self {
        Self(ValueRepr::File(file))
    }

    pub(crate) fn empty_array() -> Self {
        Self(ValueRepr::Array(Box::default()))
    }

    pub(crate) fn array(items: Vec<Self>) -> Self {
        Self(ValueRepr::Array(items.into_boxed_slice()))
    }

    pub(crate) const fn from_boxed_array(items: Box<[Self]>) -> Self {
        Self(ValueRepr::Array(items))
    }

    pub(crate) const fn empty_object() -> Self {
        Self(ValueRepr::EmptyObject)
    }

    pub(crate) fn object(object: InputObject) -> Self {
        if object.is_empty() {
            Self(ValueRepr::EmptyObject)
        } else {
            Self(ValueRepr::Object(Box::new(object)))
        }
    }

    pub(crate) fn kind(&self) -> InputKind<'_> {
        match &self.0 {
            ValueRepr::Null => InputKind::Null,
            ValueRepr::Bool(value) => InputKind::Bool(*value),
            ValueRepr::Number(number) => InputKind::Number(number),
            ValueRepr::InlineString { len, bytes } => InputKind::String(
                std::str::from_utf8(&bytes[..usize::from(*len)]).expect("InlineString holds valid UTF-8"),
            ),
            ValueRepr::HeapString(text) => InputKind::String(text),
            ValueRepr::File(file) => InputKind::File(file),
            ValueRepr::Array(items) => InputKind::Array(items),
            ValueRepr::EmptyObject => InputKind::Object(&EMPTY_OBJECT),
            ValueRepr::Object(object) => InputKind::Object(object),
        }
    }

    pub(crate) fn trim_in_place(&mut self, should_trim: impl FnOnce() -> bool, trim: impl FnOnce(&str) -> &str) {
        let Some(text) = self.as_str() else {
            return;
        };
        let trimmed = trim(text);
        if trimmed.len() == text.len() || !should_trim() {
            return;
        }
        let next = Self::string(trimmed);
        *self = next;
    }

    /// Returns whether this value is `null`.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self.0, ValueRepr::Null)
    }

    /// Returns whether this value is a boolean.
    #[must_use]
    pub const fn is_bool(&self) -> bool {
        matches!(self.0, ValueRepr::Bool(_))
    }

    /// Returns whether this value is a number.
    #[must_use]
    pub const fn is_number(&self) -> bool {
        matches!(self.0, ValueRepr::Number(_))
    }

    /// Returns whether this value is a string.
    #[must_use]
    pub const fn is_string(&self) -> bool {
        matches!(self.0, ValueRepr::InlineString { .. } | ValueRepr::HeapString(_))
    }

    /// Returns whether this value is an uploaded file.
    #[must_use]
    pub const fn is_file(&self) -> bool {
        matches!(self.0, ValueRepr::File(_))
    }

    /// Returns whether this value is an array.
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self.0, ValueRepr::Array(_))
    }

    /// Returns whether this value is an object.
    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self.0, ValueRepr::EmptyObject | ValueRepr::Object(_))
    }

    /// Returns the boolean if this value is a boolean.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self.0 {
            ValueRepr::Bool(value) => Some(value),
            _ => None,
        }
    }

    /// Returns the number if this value is a number.
    #[must_use]
    pub const fn as_number(&self) -> Option<&InputNumber> {
        match &self.0 {
            ValueRepr::Number(number) => Some(number),
            _ => None,
        }
    }

    /// Returns the string slice if this value is a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match &self.0 {
            ValueRepr::InlineString { len, bytes } => Some(inline_utf8(bytes, *len)),
            ValueRepr::HeapString(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the uploaded file if this value is an uploaded file.
    #[must_use]
    pub const fn as_file(&self) -> Option<&UploadedFile> {
        match &self.0 {
            ValueRepr::File(file) => Some(file),
            _ => None,
        }
    }

    /// Returns the slice of items if this value is an array.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match &self.0 {
            ValueRepr::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Returns the map of entries if this value is an object.
    #[must_use]
    pub fn as_object(&self) -> Option<&InputObject> {
        match &self.0 {
            ValueRepr::EmptyObject => Some(&EMPTY_OBJECT),
            ValueRepr::Object(object) => Some(object),
            _ => None,
        }
    }

    /// Returns the entry under `key` if this value is an object.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match &self.0 {
            ValueRepr::Object(object) => object.get(key),
            _ => None,
        }
    }

    pub(crate) fn into_object(self) -> Option<InputObject> {
        match self.0 {
            ValueRepr::EmptyObject => Some(InputObject::new()),
            ValueRepr::Object(object) => Some(*object),
            _ => None,
        }
    }

    /// Converts this value into JSON, leaving out uploaded file entries. Returns `None` for
    /// a file or for a non-empty list or object whose entries are all files.
    pub(crate) fn to_json(&self) -> Option<Value> {
        match self.kind() {
            InputKind::Null => Some(Value::Null),
            InputKind::Bool(value) => Some(Value::Bool(value)),
            InputKind::Number(number) => Some(number.to_json()),
            InputKind::String(text) => Some(Value::String(text.to_owned())),
            InputKind::File(_) => None,
            InputKind::Array(items) => {
                if items.is_empty() {
                    return Some(Value::Array(Vec::new()));
                }
                let values: Vec<Value> = items.iter().filter_map(Self::to_json).collect();
                (!values.is_empty()).then_some(Value::Array(values))
            }
            InputKind::Object(object) => {
                if object.is_empty() {
                    return Some(Value::Object(Map::new()));
                }
                let values = to_json_map(object);
                (!values.is_empty()).then_some(Value::Object(values))
            }
        }
    }
}

impl PartialEq for InputValue {
    fn eq(&self, other: &Self) -> bool {
        match (self.kind(), other.kind()) {
            (InputKind::Null, InputKind::Null) => true,
            (InputKind::Bool(left), InputKind::Bool(right)) => left == right,
            (InputKind::Number(left), InputKind::Number(right)) => left == right,
            (InputKind::String(left), InputKind::String(right)) => left == right,
            (InputKind::File(left), InputKind::File(right)) => left.same(right),
            (InputKind::Array(left), InputKind::Array(right)) => left == right,
            (InputKind::Object(left), InputKind::Object(right)) => left == right,
            _ => false,
        }
    }
}

impl From<Value> for InputValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::null(),
            Value::Bool(value) => Self::bool(value),
            Value::Number(number) => Self::number(InputNumber::from(number)),
            Value::String(text) => Self::from_owned_string(text),
            Value::Array(items) => Self::array(items.into_iter().map(Self::from).collect()),
            Value::Object(object) => Self::object(from_json_map(object)),
        }
    }
}

impl From<InputNumber> for InputValue {
    fn from(number: InputNumber) -> Self {
        Self::number(number)
    }
}

impl From<UploadedFile> for InputValue {
    fn from(file: UploadedFile) -> Self {
        Self::file(file)
    }
}

impl From<String> for InputValue {
    fn from(text: String) -> Self {
        Self::from_owned_string(text)
    }
}

impl From<&str> for InputValue {
    fn from(text: &str) -> Self {
        Self::string(text)
    }
}

impl From<bool> for InputValue {
    fn from(value: bool) -> Self {
        Self::bool(value)
    }
}

pub(crate) fn from_json_map(map: Map<String, Value>) -> InputObject {
    map.into_iter()
        .map(|(key, value)| (key, InputValue::from(value)))
        .collect()
}

/// Maximum JSON nesting depth accepted when parsing request bodies, matching `serde_json`'s
/// default recursion limit.
const MAX_JSON_DEPTH: usize = 128;

// Charge non-empty JSON containers toward the cumulative key-byte budget so payloads made of
// hundreds of thousands of tiny objects (`[{"":0},...]`) or arrays (`[[0],...]`) cannot bypass
// the budget and explode into tens or hundreds of megabytes of `IndexMap`/`BTreeMap`/`Vec` heap.
const JSON_OBJECT_OVERHEAD_BYTES: usize = 512;
const JSON_ARRAY_OVERHEAD_BYTES: usize = 128;

/// Limits for converting request input into a `serde_json::Map` for flashed `_old_input` or `Debug`
/// output, capping both payload bytes and container/value allocations.
pub(crate) const MAX_OLD_INPUT_BYTES: usize = 256 * 1024;
pub(crate) const MAX_OLD_INPUT_UNITS: usize = 4_096;

/// Validates a raw JSON value's nesting depth and cumulative key-byte budget without allocating
/// an [`InputValue`] tree. Returns the cumulative budget counted across all keys, array indexes
/// (each counted with its parent prefix), and non-empty container overheads, matching
/// [`from_raw_json`].
pub(crate) fn validate_raw_json(
    raw: &serde_json::value::RawValue,
    max_key_bytes: Option<usize>,
) -> Result<usize, Error> {
    enum Frame {
        Array { index: usize, parent_prefix: usize },
        Object { parent_prefix: usize },
    }

    let src = raw.get();
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut prefix = 0usize;
    let mut key_bytes = 0usize;
    let mut stack: Vec<Frame> = Vec::new();

    let charge = |key_bytes: &mut usize, cost: usize| -> Result<(), Error> {
        *key_bytes = key_bytes.saturating_add(cost);
        if let Some(limit) = max_key_bytes
            && *key_bytes > limit
        {
            return Err(crate::http::middleware::limits::json_keys_too_large(limit));
        }
        Ok(())
    };

    let enter = |prefix: &mut usize, key_bytes: &mut usize, len: usize| -> Result<usize, Error> {
        charge(key_bytes, prefix.saturating_add(len))?;
        let parent = *prefix;
        *prefix = prefix.saturating_add(len).saturating_add(1);
        Ok(parent)
    };

    // State machine: `expect_value` is true when positioned before a JSON value (either root or
    // after `[`, `,` in an array, or `:` in an object). When false, we just finished a value and
    // must inspect the enclosing container's delimiter (`,` or closing bracket).
    let mut expect_value = true;

    loop {
        skip_json_ws(bytes, &mut pos);

        if expect_value {
            match bytes.get(pos).copied() {
                Some(b'[') => {
                    if stack.len() >= MAX_JSON_DEPTH {
                        return Err(invalid_json(&"recursion limit exceeded"));
                    }
                    pos += 1;
                    skip_json_ws(bytes, &mut pos);
                    if bytes.get(pos) == Some(&b']') {
                        pos += 1;
                        expect_value = false;
                    } else {
                        charge(&mut key_bytes, JSON_ARRAY_OVERHEAD_BYTES)?;
                        let parent_prefix = enter(&mut prefix, &mut key_bytes, 1)?;
                        stack.push(Frame::Array {
                            index: 0,
                            parent_prefix,
                        });
                    }
                }
                Some(b'{') => {
                    if stack.len() >= MAX_JSON_DEPTH {
                        return Err(invalid_json(&"recursion limit exceeded"));
                    }
                    pos += 1;
                    skip_json_ws(bytes, &mut pos);
                    if bytes.get(pos) == Some(&b'}') {
                        pos += 1;
                        expect_value = false;
                    } else {
                        let key_len = scan_json_string_unescaped_len(src, &mut pos)?;
                        skip_json_ws(bytes, &mut pos);
                        if bytes.get(pos) != Some(&b':') {
                            return Err(invalid_json(&"expected `:`"));
                        }
                        pos += 1;
                        charge(&mut key_bytes, JSON_OBJECT_OVERHEAD_BYTES)?;
                        let parent_prefix = enter(&mut prefix, &mut key_bytes, key_len)?;
                        stack.push(Frame::Object { parent_prefix });
                    }
                }
                Some(b'"') => {
                    skip_json_string(bytes, &mut pos)?;
                    expect_value = false;
                }
                Some(b'n' | b't') => {
                    pos += 4;
                    expect_value = false;
                }
                Some(b'f') => {
                    pos += 5;
                    expect_value = false;
                }
                Some(b'-' | b'0'..=b'9') => {
                    skip_json_number(bytes, &mut pos);
                    expect_value = false;
                }
                _ => return Err(invalid_json(&"expected value")),
            }
        } else {
            let Some(frame) = stack.last_mut() else {
                if pos != bytes.len() {
                    return Err(invalid_json(&"trailing characters"));
                }
                return Ok(key_bytes);
            };

            match frame {
                Frame::Array { index, parent_prefix } => {
                    prefix = *parent_prefix;
                    match bytes.get(pos).copied() {
                        Some(b',') => {
                            pos += 1;
                            *index += 1;
                            let digits = index.checked_ilog10().map_or(1, |d| d as usize + 1);
                            *parent_prefix = enter(&mut prefix, &mut key_bytes, digits)?;
                            expect_value = true;
                        }
                        Some(b']') => {
                            pos += 1;
                            stack.pop();
                        }
                        _ => return Err(invalid_json(&"expected `,` or `]`")),
                    }
                }
                Frame::Object { parent_prefix } => {
                    prefix = *parent_prefix;
                    match bytes.get(pos).copied() {
                        Some(b',') => {
                            pos += 1;
                            skip_json_ws(bytes, &mut pos);
                            let key_len = scan_json_string_unescaped_len(src, &mut pos)?;
                            skip_json_ws(bytes, &mut pos);
                            if bytes.get(pos) != Some(&b':') {
                                return Err(invalid_json(&"expected `:`"));
                            }
                            pos += 1;
                            *parent_prefix = enter(&mut prefix, &mut key_bytes, key_len)?;
                            expect_value = true;
                        }
                        Some(b'}') => {
                            pos += 1;
                            stack.pop();
                        }
                        _ => return Err(invalid_json(&"expected `,` or `}`")),
                    }
                }
            }
        }
    }
}

/// Extracts a top-level string field from a validated raw JSON object without building an
/// [`InputValue`] tree. Returns `None` if the root is not an object, the key is missing, or the
/// last occurrence of the key is not a JSON string.
pub(crate) fn extract_top_level_string(raw: &str, target: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut pos = 0usize;
    skip_json_ws(bytes, &mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;
    skip_json_ws(bytes, &mut pos);
    if bytes.get(pos) == Some(&b'}') {
        return None;
    }

    let mut found: Option<String> = None;

    loop {
        skip_json_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b'"') {
            return None;
        }
        let key_start = pos;
        let has_escape = skip_json_string(bytes, &mut pos).ok()?;
        let key_matches = if !has_escape {
            &raw[key_start + 1..pos - 1] == target
        } else {
            serde_json::from_str::<String>(&raw[key_start..pos]).ok().as_deref() == Some(target)
        };

        skip_json_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        skip_json_ws(bytes, &mut pos);

        if key_matches {
            if bytes.get(pos) == Some(&b'"') {
                let val_start = pos;
                let val_escaped = skip_json_string(bytes, &mut pos).ok()?;
                found = if !val_escaped {
                    Some(raw[val_start + 1..pos - 1].to_owned())
                } else {
                    serde_json::from_str(&raw[val_start..pos]).ok()
                };
            } else {
                skip_json_value(bytes, &mut pos).ok()?;
                found = None;
            }
        } else {
            skip_json_value(bytes, &mut pos).ok()?;
        }

        skip_json_ws(bytes, &mut pos);
        match bytes.get(pos).copied() {
            Some(b',') => pos += 1,
            Some(b'}') => return found,
            _ => return None,
        }
    }
}

fn skip_json_ws(bytes: &[u8], pos: &mut usize) {
    while let Some(&byte) = bytes.get(*pos) {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            *pos += 1;
        } else {
            break;
        }
    }
}

fn skip_json_number(bytes: &[u8], pos: &mut usize) {
    while let Some(&byte) = bytes.get(*pos) {
        if matches!(byte, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
            *pos += 1;
        } else {
            break;
        }
    }
}

/// Skips a JSON string starting at `"` and returns whether it contained any `\` escape sequences.
fn skip_json_string(bytes: &[u8], pos: &mut usize) -> Result<bool, Error> {
    if bytes.get(*pos) != Some(&b'"') {
        return Err(invalid_json(&"expected string"));
    }
    *pos += 1;
    let mut escaped = false;
    let mut has_escape = false;
    while let Some(&byte) = bytes.get(*pos) {
        *pos += 1;
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
            has_escape = true;
        } else if byte == b'"' {
            return Ok(has_escape);
        }
    }
    Err(invalid_json(&"EOF while parsing a string"))
}

/// Scans a validated JSON string starting at `"` and returns its unescaped UTF-8 byte length
/// without allocating.
fn scan_json_string_unescaped_len(src: &str, pos: &mut usize) -> Result<usize, Error> {
    let bytes = src.as_bytes();
    let start = *pos;
    let has_escape = skip_json_string(bytes, pos)?;
    if !has_escape {
        return Ok(*pos - start - 2);
    }

    let inner = &bytes[start + 1..*pos - 1];
    let mut i = 0usize;
    let mut len = 0usize;
    while i < inner.len() {
        if inner[i] != b'\\' {
            len += 1;
            i += 1;
            continue;
        }
        i += 1;
        let Some(&esc) = inner.get(i) else {
            return Err(invalid_json(&"EOF while parsing a string"));
        };
        if esc == b'u' {
            let hex = inner
                .get(i + 1..i + 5)
                .and_then(|slice| std::str::from_utf8(slice).ok())
                .and_then(|s| u16::from_str_radix(s, 16).ok())
                .ok_or_else(|| invalid_json(&"invalid unicode escape"))?;
            i += 5;
            if (0xD800..=0xDBFF).contains(&hex)
                && inner.get(i..i + 2) == Some(b"\\u")
                && let Some(low) = inner
                    .get(i + 2..i + 6)
                    .and_then(|slice| std::str::from_utf8(slice).ok())
                    .and_then(|s| u16::from_str_radix(s, 16).ok())
                && (0xDC00..=0xDFFF).contains(&low)
            {
                // Valid UTF-16 surrogate pair encodes a 4-byte UTF-8 scalar value.
                i += 6;
                len += 4;
            } else {
                len += char::from_u32(u32::from(hex)).map_or(3, char::len_utf8);
            }
        } else {
            len += 1;
            i += 1;
        }
    }
    Ok(len)
}

/// Skips any single validated JSON value iteratively without allocating.
fn skip_json_value(bytes: &[u8], pos: &mut usize) -> Result<(), Error> {
    match bytes.get(*pos).copied() {
        Some(b'"') => {
            skip_json_string(bytes, pos)?;
            Ok(())
        }
        Some(b'{' | b'[') => {
            let mut nesting = 1usize;
            *pos += 1;
            while let Some(&byte) = bytes.get(*pos) {
                match byte {
                    b'"' => {
                        skip_json_string(bytes, pos)?;
                    }
                    b'{' | b'[' => {
                        nesting += 1;
                        *pos += 1;
                    }
                    b'}' | b']' => {
                        nesting -= 1;
                        *pos += 1;
                        if nesting == 0 {
                            return Ok(());
                        }
                    }
                    _ => *pos += 1,
                }
            }
            Err(invalid_json(&"EOF while parsing a value"))
        }
        Some(b'n' | b't') => {
            *pos += 4;
            Ok(())
        }
        Some(b'f') => {
            *pos += 5;
            Ok(())
        }
        Some(b'-' | b'0'..=b'9') => {
            skip_json_number(bytes, pos);
            Ok(())
        }
        _ => Err(invalid_json(&"expected value")),
    }
}

/// Parses a validated raw JSON value into an [`InputValue`] in a single `O(N)` pass, preserving
/// exact number text and enforcing [`MAX_JSON_DEPTH`] and an optional cumulative key-byte budget.
/// Returns the parsed value along with the cumulative key bytes counted across all keys and array
/// indexes (each counted with its parent prefix).
pub(crate) fn from_raw_json(
    raw: &serde_json::value::RawValue,
    max_key_bytes: Option<usize>,
) -> Result<(InputValue, usize), Error> {
    enum ParseError {
        TooLarge(usize),
        Invalid(serde_json::Error),
    }

    fn invalid(message: &str) -> ParseError {
        ParseError::Invalid(serde::de::Error::custom(message))
    }

    impl From<serde_json::Error> for ParseError {
        fn from(error: serde_json::Error) -> Self {
            Self::Invalid(error)
        }
    }

    struct Cursor<'a> {
        src: &'a str,
        pos: usize,
        depth: usize,
        prefix: usize,
        key_bytes: usize,
        max_key_bytes: Option<usize>,
    }

    impl Cursor<'_> {
        fn charge(&mut self, cost: usize) -> Result<(), ParseError> {
            self.key_bytes = self.key_bytes.saturating_add(cost);
            if let Some(limit) = self.max_key_bytes
                && self.key_bytes > limit
            {
                return Err(ParseError::TooLarge(limit));
            }
            Ok(())
        }

        /// Counts a key of `len` bytes under the current prefix, then makes the key and a dot the
        /// prefix of the keys in its value. Returns the prefix to restore after the value.
        fn enter(&mut self, len: usize) -> Result<usize, ParseError> {
            self.charge(self.prefix.saturating_add(len))?;
            let parent = self.prefix;
            self.prefix = self.prefix.saturating_add(len).saturating_add(1);
            Ok(parent)
        }

        fn skip_ws(&mut self) {
            skip_json_ws(self.src.as_bytes(), &mut self.pos);
        }

        fn peek(&self) -> Option<u8> {
            self.src.as_bytes().get(self.pos).copied()
        }

        fn parse_value(&mut self) -> Result<InputValue, ParseError> {
            self.skip_ws();
            match self.peek() {
                Some(b'n') => {
                    self.pos += 4;
                    Ok(InputValue::null())
                }
                Some(b't') => {
                    self.pos += 4;
                    Ok(InputValue::bool(true))
                }
                Some(b'f') => {
                    self.pos += 5;
                    Ok(InputValue::bool(false))
                }
                Some(b'"') => self.parse_string_value(),
                Some(b'-' | b'0'..=b'9') => Ok(InputValue::number(self.parse_number()?)),
                Some(b'[') => self.parse_array(),
                Some(b'{') => self.parse_object(),
                _ => Err(invalid("expected value")),
            }
        }

        fn scan_string_bounds(&mut self) -> serde_json::Result<(usize, usize, bool)> {
            let start = self.pos;
            self.pos += 1;
            let bytes = self.src.as_bytes();
            let mut escaped = false;
            let mut has_escape = false;
            while let Some(&byte) = bytes.get(self.pos) {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                    has_escape = true;
                } else if byte == b'"' {
                    let end = self.pos;
                    self.pos += 1;
                    return Ok((start, end, has_escape));
                }
                self.pos += 1;
            }
            Err(serde::de::Error::custom("EOF while parsing a string"))
        }

        fn parse_string(&mut self) -> serde_json::Result<String> {
            let (start, end, has_escape) = self.scan_string_bounds()?;
            if !has_escape {
                return Ok(self.src[start + 1..end].to_owned());
            }
            serde_json::from_str(&self.src[start..self.pos])
        }

        fn parse_string_value(&mut self) -> Result<InputValue, ParseError> {
            let (start, end, has_escape) = self.scan_string_bounds()?;
            if !has_escape {
                return Ok(InputValue::string(&self.src[start + 1..end]));
            }
            let text: String = serde_json::from_str(&self.src[start..self.pos])?;
            Ok(InputValue::from_owned_string(text))
        }

        fn parse_number(&mut self) -> serde_json::Result<InputNumber> {
            let start = self.pos;
            skip_json_number(self.src.as_bytes(), &mut self.pos);
            InputNumber::from_validated_str(&self.src[start..self.pos])
        }

        /// Step into an array or object, past its opening bracket.
        fn open(&mut self) -> Result<(), ParseError> {
            if self.depth >= MAX_JSON_DEPTH {
                return Err(invalid("recursion limit exceeded"));
            }
            self.depth += 1;
            self.pos += 1;
            self.skip_ws();
            Ok(())
        }

        /// Step out of an array or object, past its closing bracket.
        fn close(&mut self) {
            self.pos += 1;
            self.depth -= 1;
        }

        fn parse_array(&mut self) -> Result<InputValue, ParseError> {
            self.open()?;
            if self.peek() == Some(b']') {
                self.close();
                return Ok(InputValue::empty_array());
            }

            self.charge(JSON_ARRAY_OVERHEAD_BYTES)?;
            let parent = self.enter(1)?;
            let first = self.parse_value()?;
            self.prefix = parent;
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.close();
                    return Ok(InputValue::from_boxed_array(Box::from([first])));
                }
                Some(b',') => self.pos += 1,
                _ => return Err(invalid("expected `,` or `]`")),
            }

            let parent = self.enter(1)?;
            let second = self.parse_value()?;
            self.prefix = parent;
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.close();
                    return Ok(InputValue::from_boxed_array(Box::from([first, second])));
                }
                Some(b',') => self.pos += 1,
                _ => return Err(invalid("expected `,` or `]`")),
            }

            let mut items = Vec::with_capacity(4);
            items.push(first);
            items.push(second);
            loop {
                let index = items.len();
                let parent = self.enter(index.checked_ilog10().map_or(1, |digits| digits as usize + 1))?;
                items.push(self.parse_value()?);
                self.prefix = parent;
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.close();
                        return Ok(InputValue::array(items));
                    }
                    _ => return Err(invalid("expected `,` or `]`")),
                }
            }
        }

        fn parse_object_entry(&mut self, overhead: usize) -> Result<(String, InputValue), ParseError> {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(invalid("expected object key string"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(invalid("expected `:`"));
            }
            self.pos += 1;
            if overhead > 0 {
                self.charge(overhead)?;
            }
            let parent = self.enter(key.len())?;
            let value = self.parse_value()?;
            self.prefix = parent;
            Ok((key, value))
        }

        fn parse_object(&mut self) -> Result<InputValue, ParseError> {
            self.open()?;
            if self.peek() == Some(b'}') {
                self.close();
                return Ok(InputValue::empty_object());
            }

            let (key, value) = self.parse_object_entry(JSON_OBJECT_OVERHEAD_BYTES)?;
            self.skip_ws();
            match self.peek() {
                Some(b'}') => {
                    self.close();
                    let mut map = InputObject::with_capacity(1);
                    map.insert(key, value);
                    return Ok(InputValue::object(map));
                }
                Some(b',') => self.pos += 1,
                _ => return Err(invalid("expected `,` or `}`")),
            }

            let mut map = InputObject::with_capacity(2);
            map.insert(key, value);
            loop {
                let (key, value) = self.parse_object_entry(0)?;
                map.insert(key, value);
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.close();
                        return Ok(InputValue::object(map));
                    }
                    _ => return Err(invalid("expected `,` or `}`")),
                }
            }
        }
    }

    fn parse(cursor: &mut Cursor<'_>) -> Result<InputValue, ParseError> {
        let value = cursor.parse_value()?;
        cursor.skip_ws();
        if cursor.pos != cursor.src.len() {
            return Err(invalid("trailing characters"));
        }
        Ok(value)
    }

    let mut cursor = Cursor {
        src: raw.get(),
        pos: 0,
        depth: 0,
        prefix: 0,
        key_bytes: 0,
        max_key_bytes,
    };
    parse(&mut cursor)
        .map(|value| (value, cursor.key_bytes))
        .map_err(|error| match error {
            ParseError::TooLarge(limit) => crate::http::middleware::limits::json_keys_too_large(limit),
            ParseError::Invalid(error) => invalid_json(&error),
        })
}

/// The `400` for a request body that isn't valid JSON.
pub(crate) fn invalid_json(error: &dyn fmt::Display) -> Error {
    crate::abort_with(http::StatusCode::BAD_REQUEST, format!("Invalid JSON body: {error}"))
}

/// Clones this input value without any uploaded file entries, preserving exact number text.
/// Returns `None` for a file or for a non-empty list or object whose entries are all files.
pub(crate) fn without_files_value(value: &InputValue) -> Option<InputValue> {
    match value.kind() {
        InputKind::Null => Some(InputValue::null()),
        InputKind::Bool(value) => Some(InputValue::bool(value)),
        InputKind::Number(number) => Some(InputValue::number(number.clone())),
        InputKind::String(text) => Some(InputValue::string(text)),
        InputKind::File(_) => None,
        InputKind::Array(items) => {
            if items.is_empty() {
                return Some(InputValue::empty_array());
            }
            let values: Vec<InputValue> = items.iter().filter_map(without_files_value).collect();
            (!values.is_empty()).then(|| InputValue::array(values))
        }
        InputKind::Object(object) => {
            if object.is_empty() {
                return Some(InputValue::empty_object());
            }
            let values = without_files(object);
            (!values.is_empty()).then(|| InputValue::object(values))
        }
    }
}

pub(crate) fn without_files(object: &InputObject) -> InputObject {
    object
        .iter()
        .filter_map(|(key, value)| without_files_value(value).map(|value| (key.clone(), value)))
        .collect()
}

struct RawJsonInput<'a>(&'a InputValue);

impl Serialize for RawJsonInput<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeSeq};

        match self.0.kind() {
            InputKind::Null => serializer.serialize_unit(),
            InputKind::Bool(value) => serializer.serialize_bool(value),
            InputKind::Number(number) => number.serialize(serializer),
            InputKind::String(text) => serializer.serialize_str(text),
            InputKind::File(_) => Err(S::Error::custom("uploaded files cannot be serialized as JSON")),
            InputKind::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&RawJsonInput(item))?;
                }
                seq.end()
            }
            InputKind::Object(object) => RawJsonObject(object).serialize(serializer),
        }
    }
}

struct RawJsonObject<'a>(&'a InputObject);

impl Serialize for RawJsonObject<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0 {
            map.serialize_entry(key, &RawJsonInput(value))?;
        }
        map.end()
    }
}

pub(crate) fn to_raw_json_string(value: &InputValue) -> Option<String> {
    serde_json::to_string(&RawJsonInput(value)).ok()
}

pub(crate) fn object_to_raw_json_string(object: &InputObject) -> Option<String> {
    serde_json::to_string(&RawJsonObject(object)).ok()
}

pub(crate) fn to_json_map(object: &InputObject) -> Map<String, Value> {
    object
        .iter()
        .filter_map(|(key, value)| value.to_json().map(|value| (key.clone(), value)))
        .collect()
}

/// Converts `object` to a `serde_json::Map` within a byte and node budget, skipping entries that
/// would exceed the budget. Used for flashed `_old_input` and `Debug` formatting so large JSON
/// payloads or deeply nested forms cannot allocate hundreds of megabytes of `BTreeMap` nodes.
pub(crate) fn to_bounded_json_map(object: &InputObject, max_bytes: usize, max_units: usize) -> Map<String, Value> {
    struct Budget {
        bytes_left: usize,
        units_left: usize,
    }

    impl Budget {
        fn take(&mut self, units: usize, bytes: usize) -> bool {
            if units > self.units_left || bytes > self.bytes_left {
                return false;
            }
            self.units_left -= units;
            self.bytes_left -= bytes;
            true
        }

        fn convert_value(&mut self, value: &InputValue, key_len: usize) -> Option<Value> {
            match value.kind() {
                InputKind::File(_) => None,
                InputKind::Null => self.take(1, key_len.saturating_add(4)).then_some(Value::Null),
                InputKind::Bool(b) => self
                    .take(1, key_len.saturating_add(if b { 4 } else { 5 }))
                    .then_some(Value::Bool(b)),
                InputKind::Number(n) => self
                    .take(1, key_len.saturating_add(n.as_str().len()))
                    .then(|| n.to_json()),
                InputKind::String(s) => self
                    .take(1, key_len.saturating_add(s.len()))
                    .then(|| Value::String(s.to_owned())),
                InputKind::Array(items) => {
                    if items.is_empty() {
                        return self.take(1, key_len).then(|| Value::Array(Vec::new()));
                    }
                    if !self.take(2, key_len) {
                        return None;
                    }
                    let mut values = Vec::new();
                    for item in items {
                        if let Some(converted) = self.convert_value(item, 0) {
                            values.push(converted);
                        }
                    }
                    (!values.is_empty()).then_some(Value::Array(values))
                }
                InputKind::Object(sub) => {
                    if sub.is_empty() {
                        return self.take(1, key_len).then(|| Value::Object(Map::new()));
                    }
                    if !self.take(8, key_len) {
                        return None;
                    }
                    let map = self.convert_object(sub);
                    (!map.is_empty()).then_some(Value::Object(map))
                }
            }
        }

        fn convert_object(&mut self, object: &InputObject) -> Map<String, Value> {
            let mut map = Map::new();
            for (key, value) in object {
                if self.units_left == 0 {
                    break;
                }
                if let Some(converted) = self.convert_value(value, key.len()) {
                    map.insert(key.clone(), converted);
                }
            }
            map
        }
    }

    let mut budget = Budget {
        bytes_left: max_bytes,
        units_left: max_units,
    };
    if object.is_empty() || !budget.take(8, 0) {
        return Map::new();
    }
    budget.convert_object(object)
}

fn push_array_item(items: &mut Box<[InputValue]>, item: InputValue) -> &mut InputValue {
    let mut vec = std::mem::take(items).into_vec();
    vec.push(item);
    *items = vec.into_boxed_slice();
    items.last_mut().expect("just pushed")
}

/// Inserts an uploaded file at its bracket-parsed `segments` into `input`. If another value or
/// upload already occupies that path or a non-container prefix of it, leaves `input` untouched and
/// records the conflicting path segments in `conflicts`.
pub(crate) fn insert_file(
    input: &mut InputObject,
    segments: &[String],
    file: UploadedFile,
    conflicts: &mut Vec<Vec<String>>,
) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if first.is_empty() {
        return;
    }

    if rest.is_empty() {
        if input.contains_key(first) {
            record_conflict(conflicts, vec![first.clone()]);
            return;
        }
        input.insert(first.clone(), InputValue::file(file));
        return;
    }

    let mut resolved = vec![first.clone()];
    let mut target = input.entry(first.clone()).or_insert_with(|| {
        if rest[0].is_empty() {
            InputValue::empty_array()
        } else {
            InputValue::empty_object()
        }
    });

    for (index, segment) in rest.iter().enumerate() {
        let is_last = index + 1 == rest.len();
        let next_is_empty = rest.get(index + 1).is_some_and(String::is_empty);
        let new_container = || {
            if next_is_empty {
                InputValue::empty_array()
            } else {
                InputValue::empty_object()
            }
        };

        if matches!(target.0, ValueRepr::EmptyObject) {
            target.0 = ValueRepr::Object(Box::new(InputObject::new()));
        }

        if segment.is_empty() {
            match &mut target.0 {
                ValueRepr::Array(items) => {
                    resolved.push(items.len().to_string());
                    if is_last {
                        push_array_item(items, InputValue::file(file));
                        return;
                    }
                    target = push_array_item(items, new_container());
                }
                ValueRepr::Object(map) => {
                    let key = (0usize..)
                        .map(|n| n.to_string())
                        .find(|key| !map.contains_key(key))
                        .expect("unbounded range");
                    resolved.push(key.clone());
                    if is_last {
                        map.insert(key, InputValue::file(file));
                        return;
                    }
                    target = map.entry(key).or_insert_with(new_container);
                }
                _ => {
                    record_conflict(conflicts, resolved);
                    return;
                }
            }
            continue;
        }

        let descend_index = if let ValueRepr::Array(items) = &target.0 {
            segment.parse::<usize>().ok().filter(|position| *position < items.len())
        } else {
            None
        };
        if let Some(position) = descend_index {
            resolved.push(segment.clone());
            if is_last {
                record_conflict(conflicts, resolved);
                return;
            }
            let ValueRepr::Array(items) = &mut target.0 else {
                unreachable!()
            };
            target = &mut items[position];
            continue;
        }
        if let ValueRepr::Array(items) = &mut target.0 {
            let entries = std::mem::take(items)
                .into_vec()
                .into_iter()
                .enumerate()
                .map(|(position, item)| (position.to_string(), item))
                .collect();
            target.0 = ValueRepr::Object(Box::new(entries));
        }

        match &mut target.0 {
            ValueRepr::Object(map) => {
                resolved.push(segment.clone());
                if is_last {
                    if map.contains_key(segment) {
                        record_conflict(conflicts, resolved);
                        return;
                    }
                    map.insert(segment.clone(), InputValue::file(file));
                    return;
                }
                target = map.entry(segment.clone()).or_insert_with(new_container);
            }
            _ => {
                record_conflict(conflicts, resolved);
                return;
            }
        }
    }
}

fn record_conflict(conflicts: &mut Vec<Vec<String>>, path: Vec<String>) {
    if !conflicts.contains(&path) {
        conflicts.push(path);
    }
}

/// Applies a JSON-map transform to the non-file entries of `input`, keeping any uploaded files in
/// place.
fn transform_object(input: &mut InputObject, transform: &dyn Fn(&mut Map<String, Value>)) {
    let mut json = to_json_map(input);
    transform(&mut json);
    sync_json_object(input, json);
}

fn sync_json_object(target: &mut InputObject, mut updated: Map<String, Value>) {
    target.retain(|key, value| match updated.remove(key) {
        Some(next) => {
            sync_json_value(value, next);
            true
        }
        None => preserve_files(value),
    });
    for (key, value) in updated {
        target.insert(key, InputValue::from(value));
    }
}

fn sync_json_value(target: &mut InputValue, updated: Value) {
    match (&mut target.0, updated) {
        (ValueRepr::EmptyObject, Value::Object(updated)) => {
            if !updated.is_empty() {
                *target = InputValue::object(from_json_map(updated));
            }
        }
        (ValueRepr::Object(object), Value::Object(updated)) => {
            sync_json_object(object, updated);
            if object.is_empty() {
                target.0 = ValueRepr::EmptyObject;
            }
        }
        (ValueRepr::Array(items), Value::Array(updated)) => {
            let mut next = updated.into_iter();
            let mut kept = Vec::with_capacity(items.len());
            for mut item in std::mem::take(items).into_vec() {
                if item.is_file() {
                    kept.push(item);
                } else if let Some(value) = next.next() {
                    sync_json_value(&mut item, value);
                    kept.push(item);
                } else if preserve_files(&mut item) {
                    kept.push(item);
                }
            }
            kept.extend(next.map(InputValue::from));
            *items = kept.into_boxed_slice();
        }
        (ValueRepr::Number(number), updated) if number.to_json() == updated => {}
        (ValueRepr::File(_), _) => {}
        (_, updated) => *target = InputValue::from(updated),
    }
}

fn preserve_files(value: &mut InputValue) -> bool {
    match &mut value.0 {
        ValueRepr::File(_) => true,
        ValueRepr::Array(items) => {
            let mut vec = std::mem::take(items).into_vec();
            vec.retain_mut(preserve_files);
            let non_empty = !vec.is_empty();
            *items = vec.into_boxed_slice();
            non_empty
        }
        ValueRepr::Object(object) => {
            object.retain(|_, item| preserve_files(item));
            if object.is_empty() {
                value.0 = ValueRepr::EmptyObject;
                false
            } else {
                true
            }
        }
        _ => false,
    }
}

/// The input names that always hold passwords: `Debug` redacts them, and nothing flashes them as
/// old input.
pub(crate) const PASSWORD_FIELDS: [&str; 3] = ["password", "password_confirmation", "current_password"];

type StringTransform = dyn Fn(&str, &mut InputValue) + Send + Sync;
type ObjectTransform = dyn Fn(&mut Map<String, Value>) + Send + Sync;

/// `Strings` rewrites each string by its dot path, so it also reaches JSON lists and single values,
/// which Laravel keys as the list's items: `0`, `1`, and so on.
/// `Object` holds a [`Request::transform_input`](crate::http::Request::transform_input) closure,
/// which sees only an object's fields.
#[derive(Clone)]
pub(crate) enum Transform {
    Strings(Arc<StringTransform>),
    Object(Arc<ObjectTransform>),
}

impl Transform {
    fn same_kind(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    #[cfg(test)]
    pub(crate) fn apply_value(&self, value: &mut InputValue) {
        apply_transforms(std::slice::from_ref(self), value);
    }

    pub(crate) fn apply_input(&self, input: &mut InputObject) {
        apply_input_transforms(std::slice::from_ref(self), input);
    }
}

fn apply_transforms(transforms: &[Transform], value: &mut InputValue) {
    match &mut value.0 {
        ValueRepr::Object(input) => apply_input_transforms(transforms, input),
        ValueRepr::EmptyObject => {
            if transforms
                .iter()
                .any(|transform| matches!(transform, Transform::Object(_)))
            {
                let mut map = InputObject::new();
                apply_input_transforms(transforms, &mut map);
                *value = InputValue::object(map);
            }
        }
        ValueRepr::Array(_) => {
            for batch in transforms.chunk_by(Transform::same_kind) {
                if matches!(batch[0], Transform::Strings(_)) {
                    each_string(value, &mut String::new(), false, batch);
                }
            }
        }
        ValueRepr::InlineString { .. } | ValueRepr::HeapString(_) => run_string_transforms("0", value, transforms),
        _ => {}
    }
}

fn apply_input_transforms(transforms: &[Transform], input: &mut InputObject) {
    for batch in transforms.chunk_by(Transform::same_kind) {
        match &batch[0] {
            Transform::Strings(_) => each_field_string(input, &mut String::new(), false, batch),
            Transform::Object(_) => transform_object(input, &|json| {
                for transform in batch {
                    if let Transform::Object(f) = transform {
                        f(json);
                    }
                }
            }),
        }
    }
}

fn run_string_transforms(path: &str, value: &mut InputValue, transforms: &[Transform]) {
    for transform in transforms {
        if let Transform::Strings(f) = transform {
            f(path, value);
            if !value.is_string() {
                break;
            }
        }
    }
}

fn each_string(value: &mut InputValue, path: &mut String, nested: bool, transforms: &[Transform]) {
    match &mut value.0 {
        ValueRepr::InlineString { .. } | ValueRepr::HeapString(_) => run_string_transforms(path, value, transforms),
        ValueRepr::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                each_child_string(item, index, path, nested, transforms);
            }
        }
        ValueRepr::Object(fields) => each_field_string(fields, path, nested, transforms),
        _ => {}
    }
}

fn each_field_string(fields: &mut InputObject, path: &mut String, nested: bool, transforms: &[Transform]) {
    for (key, item) in fields.iter_mut() {
        each_child_string(item, key, path, nested, transforms);
    }
}

fn each_child_string(
    item: &mut InputValue,
    key: impl fmt::Display,
    path: &mut String,
    nested: bool,
    transforms: &[Transform],
) {
    if !matches!(
        item.0,
        ValueRepr::InlineString { .. } | ValueRepr::HeapString(_) | ValueRepr::Array(_) | ValueRepr::Object(_)
    ) {
        return;
    }
    let parent = path.len();
    let separator = if nested { "." } else { "" };
    let _ = write!(path, "{separator}{key}");
    each_string(item, path, true, transforms);
    path.truncate(parent);
}

#[derive(Clone, Default)]
pub struct Transforms(Vec<Transform>);

impl Transforms {
    pub(crate) fn of(extensions: &http::Extensions) -> Option<&Self> {
        extensions.get()
    }

    pub(crate) fn push(&mut self, transform: Transform) {
        self.0.push(transform);
    }

    pub(crate) fn has_object_transforms(&self) -> bool {
        self.0.iter().any(|transform| matches!(transform, Transform::Object(_)))
    }

    pub(crate) fn apply_top_level_string(&self, path: &str, text: String) -> Option<String> {
        let mut value = InputValue::from_owned_string(text);
        run_string_transforms(path, &mut value, &self.0);
        value.as_str().map(str::to_owned)
    }

    pub(crate) fn apply_value(&self, value: &mut InputValue) {
        apply_transforms(&self.0, value);
    }

    pub(crate) fn apply_input(&self, input: &mut InputObject) {
        apply_input_transforms(&self.0, input);
    }
}

impl fmt::Debug for Transforms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Transforms").field(&self.0.len()).finish()
    }
}

pub fn parse_form(query: &str) -> InputObject {
    parse_pairs(fields(query.as_bytes()))
}

/// Check that an `application/x-www-form-urlencoded` body has at most `max_fields` fields, since a
/// field takes far more memory than the few bytes it may be sent in.
pub fn check_form_fields(body: &[u8], max_fields: usize) -> Result<(), Error> {
    if url::form_urlencoded::parse(body).nth(max_fields).is_some() {
        return Err(too_many_fields(max_fields));
    }

    Ok(())
}

/// Parse an `application/x-www-form-urlencoded` body that [`check_form_fields`] accepted.
pub fn parse_form_body(body: &[u8]) -> InputObject {
    parse_pairs(fields(body))
}

/// The string a form body's top-level `name` field would hold in [`parse_form_body`]'s input, read
/// without building that input. The last field named `name` wins, and a later `name[...]` field
/// turns it into a list or map. `name` must be a plain key, without brackets, as `_method`,
/// `_token`, and `_form` are.
pub(crate) fn top_level_form_string(body: &[u8], name: &str) -> Option<String> {
    let mut found = None;

    for (key, value) in url::form_urlencoded::parse(body) {
        let Some(rest) = key.strip_prefix(name) else { continue };
        if rest.is_empty() {
            found = Some(value);
        } else if rest.starts_with('[')
            && let Some(segments) = key_segments(&key)
        {
            found = (segments.len() == 1).then_some(value);
        }
    }

    found.map(std::borrow::Cow::into_owned)
}

fn fields(form: &[u8]) -> impl Iterator<Item = (String, String)> {
    url::form_urlencoded::parse(form).map(|(name, value)| (name.into_owned(), value.into_owned()))
}

pub fn too_many_fields(max_fields: usize) -> Error {
    crate::http::middleware::limits::post_too_large(format!(
        "the form has more than {max_fields} fields (`SERVER_MAX_INPUT_VARS`)"
    ))
}

pub fn parse_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> InputObject {
    let mut input = IndexMap::new();

    for (key, value) in pairs {
        let Some(segments) = key_segments(&key) else { continue };
        let mut segments = segments.into_iter();
        let Some(first) = segments.next().filter(|first| !first.is_empty()) else {
            continue;
        };
        insert_field(&mut input, first, segments, value);
    }

    form_object(input)
}

/// A form value while its fields are inserted. A list stays a `Vec`, so each `[]` field appends
/// in constant time, until [`form_object`] turns the form into compact [`InputValue`]s.
enum FormValue {
    Text(String),
    List(Vec<Self>),
    Map(Box<IndexMap<String, Self>>),
}

impl FormValue {
    fn into_input(self) -> InputValue {
        match self {
            Self::Text(text) => InputValue::from_owned_string(text),
            Self::List(items) => InputValue::array(items.into_iter().map(Self::into_input).collect()),
            Self::Map(fields) => InputValue::object(form_object(*fields)),
        }
    }
}

fn form_object(fields: IndexMap<String, FormValue>) -> InputObject {
    fields
        .into_iter()
        .map(|(key, value)| (key, value.into_input()))
        .collect()
}

/// The deepest bracket nesting a key may have. `insert` recurses once per level, so without
/// a limit a long enough key would overflow the stack and abort the process.
const MAX_NESTING: usize = 64;

pub fn key_segments(key: &str) -> Option<Vec<String>> {
    let Some(bracket) = key.find('[') else {
        return Some(vec![key.to_owned()]);
    };

    let mut segments = vec![key[..bracket].to_owned()];
    let mut rest = &key[bracket..];

    while let Some(stripped) = rest.strip_prefix('[') {
        let Some(end) = stripped.find(']') else { break };
        if segments.len() > MAX_NESTING {
            return None;
        }
        segments.push(stripped[..end].to_owned());
        rest = &stripped[end + 1..];
    }

    Some(segments)
}

fn insert(target: &mut FormValue, segment: String, mut rest: impl Iterator<Item = String>, value: String) {
    if segment.is_empty() {
        let item = match rest.next() {
            None => FormValue::Text(value),
            Some(next) => {
                let mut item = FormValue::Text(String::new());
                insert(&mut item, next, rest, value);
                item
            }
        };
        match target {
            FormValue::List(items) => items.push(item),
            _ => *target = FormValue::List(vec![item]),
        }
        return;
    }

    if !matches!(target, FormValue::Map(_)) {
        *target = FormValue::Map(Box::new(IndexMap::with_capacity(1)));
    }
    let FormValue::Map(fields) = target else { unreachable!() };

    insert_field(fields, segment, rest, value);
}

fn insert_field(
    fields: &mut IndexMap<String, FormValue>,
    segment: String,
    mut rest: impl Iterator<Item = String>,
    value: String,
) {
    match rest.next() {
        None => {
            fields.insert(segment, FormValue::Text(value));
        }
        Some(next) => {
            let child = fields.entry(segment).or_insert_with(|| FormValue::Text(String::new()));
            insert(child, next, rest, value);
        }
    }
}

pub fn get<'a>(input: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let mut value = input.get(segments.next()?)?;

    for segment in segments {
        value = match value {
            Value::Object(object) => object.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

pub(crate) fn get_input<'a>(input: &'a InputObject, path: &str) -> Option<&'a InputValue> {
    let mut segments = path.split('.');
    let value = input.get(segments.next()?)?;
    descend_input(value, segments)
}

pub(crate) fn descend_input<'a, 's>(
    mut value: &'a InputValue,
    segments: impl Iterator<Item = &'s str>,
) -> Option<&'a InputValue> {
    for segment in segments {
        value = match value.kind() {
            InputKind::Object(object) => object.get(segment)?,
            InputKind::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

pub(crate) fn get_mut_segments<'a, S: AsRef<str>>(
    input: &'a mut Map<String, Value>,
    segments: &[S],
) -> Option<&'a mut Value> {
    let (first, rest) = segments.split_first()?;
    let mut value = input.get_mut(first.as_ref())?;

    for segment in rest {
        let segment = segment.as_ref();
        value = match value {
            Value::Object(object) => object.get_mut(segment)?,
            Value::Array(items) => items.get_mut(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

/// Remove the value at a dot-notation path. A list item becomes `null`
/// instead, so the items after it keep their indexes.
pub fn forget(input: &mut Map<String, Value>, path: &str) {
    forget_segments(input, &path.split('.').collect::<Vec<_>>());
}

/// Remove the value at exact path segments, without splitting map keys on `.`. A list item becomes
/// `null` instead, so the items after it keep their indexes.
pub(crate) fn forget_segments<S: AsRef<str>>(input: &mut Map<String, Value>, segments: &[S]) {
    let Some((last, parents)) = segments.split_last() else {
        return;
    };
    let last = last.as_ref();
    if parents.is_empty() {
        input.remove(last);
        return;
    }

    match get_mut_segments(input, parents) {
        Some(Value::Object(object)) => {
            object.remove(last);
        }
        Some(Value::Array(items)) => {
            if let Some(item) = last.parse::<usize>().ok().and_then(|index| items.get_mut(index)) {
                *item = Value::Null;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_flat_and_bracketed_keys() {
        let input = parse_form("name=Taylor&tags[]=a&tags[]=b&user[address][city]=Little+Rock&empty=");

        assert_eq!(
            Value::Object(to_json_map(&input)),
            json!({
                "name": "Taylor",
                "tags": ["a", "b"],
                "user": { "address": { "city": "Little Rock" } },
                "empty": "",
            })
        );
    }

    #[test]
    fn fields_without_a_name_are_dropped() {
        let input = parse_form("name=Taylor&=x&[role]=admin&[]=y");

        assert_eq!(Value::Object(to_json_map(&input)), json!({ "name": "Taylor" }));
    }

    #[test]
    fn keys_nested_too_deeply_are_dropped() {
        let allowed = format!("ok{}=1", "[a]".repeat(MAX_NESTING));
        let too_deep = format!("deep{}=1", "[a]".repeat(MAX_NESTING + 1));
        let input = parse_form(&format!("{allowed}&{too_deep}&name=Taylor"));

        assert!(input.contains_key("ok"));
        assert!(!input.contains_key("deep"));
        assert_eq!(input.get("name").and_then(InputValue::as_str), Some("Taylor"));
    }

    #[test]
    fn a_very_deep_key_does_not_overflow_the_stack() {
        let query = format!("a{}=1", "[b]".repeat(20_000));
        let input = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_form(&query))
            .expect("the thread spawns")
            .join()
            .expect("parsing doesn't panic");

        assert!(input.is_empty());
    }

    #[test]
    fn reads_a_top_level_form_string_as_the_parsed_form_holds_it() {
        let deep = format!("_method{}=PUT", "[a]".repeat(MAX_NESTING + 1));
        for body in [
            "",
            "_method=PUT",
            "_method=PATCH&_method=PUT",
            "_method[x]=1&_method=PUT",
            "_method=PUT&_method[x]=1",
            "_method=PUT&_method[]=1",
            "_method[=PUT",
            "_method=PUT&_method[=PATCH",
            "_methods=PUT&_method_=PATCH",
            "%5Fmethod=PU%54",
            "_method=PUT&other[_method]=PATCH",
            &format!("_method=PUT&{deep}"),
        ] {
            let parsed = parse_form_body(body.as_bytes());

            assert_eq!(
                top_level_form_string(body.as_bytes(), "_method").as_deref(),
                parsed.get("_method").and_then(InputValue::as_str),
                "{body}"
            );
        }
    }

    #[test]
    fn builds_long_lists_and_replaces_values_as_later_fields_nest_them() {
        let input = parse_form(&format!(
            "{}&a=x&a[k]=y&b[k]=y&b[]=z&c[0]=x&c[0]=y",
            "list[]=1&".repeat(100_000)
        ));

        assert_eq!(input["list"].as_array().map(<[InputValue]>::len), Some(100_000));
        assert_eq!(
            Value::Object(to_json_map(&input)),
            json!({
                "list": vec!["1"; 100_000],
                "a": { "k": "y" },
                "b": ["z"],
                "c": { "0": "y" },
            })
        );
    }

    fn user() -> Map<String, Value> {
        let Value::Object(input) = json!({ "user": { "roles": ["admin"] } }) else {
            unreachable!("the input is an object")
        };
        input
    }

    #[test]
    fn looks_up_dot_paths_through_objects_and_arrays() {
        assert_eq!(get(&user(), "user.roles.0"), Some(&json!("admin")));
        assert_eq!(get(&user(), "user.missing"), None);
    }

    #[test]
    fn forgets_dot_paths_through_arrays_and_keeps_list_indexes() {
        let Value::Object(mut input) = json!({ "cards": [{ "cvc": "123", "name": "a" }, { "cvc": "456" }] }) else {
            unreachable!("the input is an object")
        };

        forget(&mut input, "cards.1.cvc");
        forget(&mut input, "cards.0");
        forget(&mut input, "cards.0.name");
        forget(&mut input, "cards.5.cvc");

        assert_eq!(Value::Object(input), json!({ "cards": [null, {}] }));
    }

    #[test]
    fn from_raw_json_preserves_number_text_and_escapes_and_limits_depth() {
        let json = r#"{
            "plain": "hello",
            "escaped": "line1\n\u0024ok",
            "exact": 12345678901234567890.1234567890,
            "trailing": 12.00,
            "nested": [true, false, null, -0, 1e400]
        }"#;
        let raw: &serde_json::value::RawValue = serde_json::from_str(json).unwrap();
        let (parsed, _) = from_raw_json(raw, None).unwrap();
        assert_eq!(parsed.get("plain").and_then(InputValue::as_str), Some("hello"));
        assert_eq!(parsed.get("escaped").and_then(InputValue::as_str), Some("line1\n$ok"));
        assert_eq!(
            parsed
                .get("exact")
                .and_then(InputValue::as_number)
                .map(InputNumber::as_str),
            Some("12345678901234567890.1234567890")
        );
        assert_eq!(
            parsed
                .get("trailing")
                .and_then(InputValue::as_number)
                .map(InputNumber::as_str),
            Some("12.00")
        );
        let nested = parsed.get("nested").and_then(InputValue::as_array).unwrap();
        assert_eq!(nested[3].as_number().map(InputNumber::as_str), Some("-0"));
        assert_eq!(nested[4].as_number().map(InputNumber::as_str), Some("1e400"));

        let ok_depth = format!("{}{}", "[".repeat(MAX_JSON_DEPTH), "]".repeat(MAX_JSON_DEPTH));
        let ok_raw: &serde_json::value::RawValue = serde_json::from_str(&ok_depth).unwrap();
        assert!(from_raw_json(ok_raw, None).is_ok());

        let too_deep = format!("{}{}", "[".repeat(MAX_JSON_DEPTH + 1), "]".repeat(MAX_JSON_DEPTH + 1));
        let too_deep_raw: &serde_json::value::RawValue = serde_json::from_str(&too_deep).unwrap();
        let err = from_raw_json(too_deep_raw, Some(1024 * 1024)).unwrap_err();
        assert_eq!(err.status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn from_raw_json_counts_nested_key_bytes_and_restores_sibling_prefixes() {
        let json = r#"{"outer":{"inner":[10,20]},"sibling":[0,0,0]}"#;
        // Key bytes: outer (5) + outer.inner (11) + outer.inner.0 (13) + outer.inner.1 (13)
        // + sibling (7) + sibling.0 (9) + sibling.1 (9) + sibling.2 (9) = 76.
        // Container overhead: 2 non-empty objects (2 * 512) + 2 non-empty arrays (2 * 128) = 1280.
        let expected = 76 + 2 * JSON_OBJECT_OVERHEAD_BYTES + 2 * JSON_ARRAY_OVERHEAD_BYTES;
        let raw: &serde_json::value::RawValue = serde_json::from_str(json).unwrap();
        let (_, key_bytes) = from_raw_json(raw, Some(expected)).unwrap();
        assert_eq!(key_bytes, expected);

        let err = from_raw_json(raw, Some(expected - 1)).unwrap_err();
        assert_eq!(err.status(), http::StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn validate_raw_json_matches_from_raw_json_budget_and_depth() {
        let samples = [
            r#"{"outer":{"inner":[10,20]},"sibling":[0,0,0]}"#,
            r#"{"empty_arr":[],"empty_obj":{},"after":1}"#,
            r#"{"escaped\n\u0024key":{"\uD83D\uDE00":[1,2,3,4,5,6,7,8,9,10,11]}}"#,
            r#"[null,true,false,-0,1.5e10,{"a":{"b":[]}}]"#,
            r#"{}"#,
            r#"[]"#,
            r#"42"#,
        ];

        for json in samples {
            let raw: &serde_json::value::RawValue = serde_json::from_str(json).unwrap();
            let (_, parsed_bytes) = from_raw_json(raw, None).unwrap();
            let validated_bytes = validate_raw_json(raw, Some(parsed_bytes)).unwrap();
            assert_eq!(validated_bytes, parsed_bytes, "mismatch for {json}");
            if parsed_bytes > 0 {
                let err = validate_raw_json(raw, Some(parsed_bytes - 1)).unwrap_err();
                assert_eq!(err.status(), http::StatusCode::PAYLOAD_TOO_LARGE, "budget for {json}");
            }
        }

        let ok_depth = format!("{}{}", "[".repeat(MAX_JSON_DEPTH), "]".repeat(MAX_JSON_DEPTH));
        let ok_raw: &serde_json::value::RawValue = serde_json::from_str(&ok_depth).unwrap();
        assert!(validate_raw_json(ok_raw, None).is_ok());

        let too_deep = format!("{}{}", "[".repeat(MAX_JSON_DEPTH + 1), "]".repeat(MAX_JSON_DEPTH + 1));
        let too_deep_raw: &serde_json::value::RawValue = serde_json::from_str(&too_deep).unwrap();
        let err = validate_raw_json(too_deep_raw, None).unwrap_err();
        assert_eq!(err.status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn extract_top_level_string_handles_escapes_duplicates_and_nesting() {
        assert_eq!(
            extract_top_level_string(r#"{"nested":{"_token":"inner"},"_token":"outer"}"#, "_token"),
            Some("outer".into())
        );
        assert_eq!(
            extract_top_level_string(r#"{"nested":{"_token":"inner"}}"#, "_token"),
            None
        );
        assert_eq!(
            extract_top_level_string(r#"{"_token":"first","_token":"second"}"#, "_token"),
            Some("second".into())
        );
        assert_eq!(
            extract_top_level_string(r#"{"_token":"first","_token":123}"#, "_token"),
            None
        );
        assert_eq!(
            extract_top_level_string(r#"{"\u005ftoken":"val\n\u0024"}"#, "_token"),
            Some("val\n$".into())
        );
        assert_eq!(extract_top_level_string(r#"["_token","val"]"#, "_token"), None);
    }

    #[test]
    fn inline_and_heap_boundaries_round_trip_and_trim_in_place() {
        assert_eq!(std::mem::size_of::<InputValue>(), 24);

        for len in [0, 1, 21, 22, 23, 64] {
            let text = "a".repeat(len);
            let value = InputValue::from(text.clone());
            assert_eq!(value.as_str(), Some(text.as_str()));

            let mut padded = InputValue::from(format!(" {text} "));
            padded.trim_in_place(|| true, str::trim);
            assert_eq!(padded.as_str(), Some(text.as_str()));
        }

        let short_num = InputNumber::from_validated_str("1234567890123456789012").unwrap();
        assert_eq!(short_num.as_str(), "1234567890123456789012");
        let long_num = InputNumber::from_validated_str("12345678901234567890123").unwrap();
        assert_eq!(long_num.as_str(), "12345678901234567890123");
    }
}
