use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use super::upload::UploadedFile;
use crate::error::Error;

/// A map of submitted request fields to their [`InputValue`]s, preserving insertion order.
pub type InputObject = IndexMap<String, InputValue>;

/// A JSON number submitted in request input, preserving its exact numeric text.
#[derive(Clone)]
pub struct InputNumber(Box<serde_json::value::RawValue>);

impl InputNumber {
    pub(crate) fn from_f64(value: f64) -> Option<Self> {
        serde_json::Number::from_f64(value).map(Self::from)
    }

    /// Returns the exact JSON text of this number, such as `12.00` or `1e400`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    /// Returns this number as an `i64` if it is an integer in range.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        self.0.get().parse().ok()
    }

    /// Returns this number as a `u64` if it is an integer in range.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        self.0.get().parse().ok()
    }

    pub(crate) fn as_i128(&self) -> Option<i128> {
        self.0.get().parse().ok()
    }

    pub(crate) fn as_u128(&self) -> Option<u128> {
        self.0.get().parse().ok()
    }

    /// Returns this number as a finite `f64`, or `None` if it overflows.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        self.0.get().parse::<f64>().ok().filter(|float| float.is_finite())
    }

    /// Whether this number is written with a decimal point or exponent and fits in a finite `f64`.
    pub(crate) fn is_f64(&self) -> bool {
        self.0.get().bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E')) && self.as_f64().is_some()
    }

    pub(crate) fn to_json(&self) -> Value {
        serde_json::from_str(self.0.get()).map_or_else(|_| Value::String(self.0.get().to_owned()), Value::Number)
    }
}

impl fmt::Debug for InputNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("InputNumber").field(&self.0.get()).finish()
    }
}

impl fmt::Display for InputNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.get())
    }
}

impl PartialEq for InputNumber {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl Eq for InputNumber {}

impl Serialize for InputNumber {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl From<serde_json::Number> for InputNumber {
    fn from(number: serde_json::Number) -> Self {
        Self(
            serde_json::value::RawValue::from_string(number.to_string())
                .expect("serde_json::Number formats as a valid JSON number"),
        )
    }
}

macro_rules! from_int_input_number {
    ($($kind:ty),+ $(,)?) => {
        $(
            impl From<$kind> for InputNumber {
                fn from(value: $kind) -> Self {
                    Self(
                        serde_json::value::RawValue::from_string(value.to_string())
                            .expect("integers format as valid JSON numbers"),
                    )
                }
            }
        )+
    };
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
#[derive(Debug, Clone)]
pub enum InputValue {
    /// A `null` value, including an empty string converted by
    /// [`ConvertEmptyStringsToNull`](crate::http::middleware::ConvertEmptyStringsToNull).
    Null,
    /// A JSON boolean.
    Bool(bool),
    /// A JSON number.
    Number(InputNumber),
    /// A text value from a query parameter, form field, or JSON string.
    String(String),
    /// A file uploaded with a `multipart/form-data` request.
    File(UploadedFile),
    /// A list of submitted values, such as a JSON array or `tags[]` form fields.
    Array(Vec<InputValue>),
    /// A nested object of submitted values, such as a JSON object or `user[name]` form fields.
    Object(InputObject),
}

impl InputValue {
    /// Returns whether this value is [`InputValue::Null`].
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns whether this value is [`InputValue::Bool`].
    #[must_use]
    pub const fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns whether this value is [`InputValue::Number`].
    #[must_use]
    pub const fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    /// Returns whether this value is [`InputValue::String`].
    #[must_use]
    pub const fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Returns whether this value is [`InputValue::File`].
    #[must_use]
    pub const fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }

    /// Returns whether this value is [`InputValue::Array`].
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns whether this value is [`InputValue::Object`].
    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    /// Returns the boolean if this value is [`InputValue::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the number if this value is [`InputValue::Number`].
    #[must_use]
    pub const fn as_number(&self) -> Option<&InputNumber> {
        match self {
            Self::Number(number) => Some(number),
            _ => None,
        }
    }

    /// Returns the string slice if this value is [`InputValue::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the uploaded file if this value is [`InputValue::File`].
    #[must_use]
    pub const fn as_file(&self) -> Option<&UploadedFile> {
        match self {
            Self::File(file) => Some(file),
            _ => None,
        }
    }

    /// Returns the slice of items if this value is [`InputValue::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Returns the map of entries if this value is [`InputValue::Object`].
    #[must_use]
    pub const fn as_object(&self) -> Option<&InputObject> {
        match self {
            Self::Object(object) => Some(object),
            _ => None,
        }
    }

    /// Returns the entry under `key` if this value is [`InputValue::Object`].
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_object()?.get(key)
    }

    /// Converts this value into JSON, leaving out [`InputValue::File`] entries. Returns `None` for
    /// a file or for a non-empty list or object whose entries are all files.
    pub(crate) fn to_json(&self) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Bool(value) => Some(Value::Bool(*value)),
            Self::Number(number) => Some(number.to_json()),
            Self::String(text) => Some(Value::String(text.clone())),
            Self::File(_) => None,
            Self::Array(items) => {
                if items.is_empty() {
                    return Some(Value::Array(Vec::new()));
                }
                let values: Vec<Value> = items.iter().filter_map(Self::to_json).collect();
                (!values.is_empty()).then_some(Value::Array(values))
            }
            Self::Object(object) => {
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
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Number(left), Self::Number(right)) => left == right,
            (Self::String(left), Self::String(right)) => left == right,
            (Self::File(left), Self::File(right)) => left.same(right),
            (Self::Array(left), Self::Array(right)) => left == right,
            (Self::Object(left), Self::Object(right)) => left == right,
            _ => false,
        }
    }
}

impl From<Value> for InputValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(number) => Self::Number(InputNumber::from(number)),
            Value::String(text) => Self::String(text),
            Value::Array(items) => Self::Array(items.into_iter().map(Self::from).collect()),
            Value::Object(object) => Self::Object(from_json_map(object)),
        }
    }
}

impl From<UploadedFile> for InputValue {
    fn from(file: UploadedFile) -> Self {
        Self::File(file)
    }
}

impl From<String> for InputValue {
    fn from(text: String) -> Self {
        Self::String(text)
    }
}

impl From<&str> for InputValue {
    fn from(text: &str) -> Self {
        Self::String(text.to_owned())
    }
}

impl From<bool> for InputValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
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

    impl<'a> Cursor<'a> {
        /// Counts a key of `len` bytes under the current prefix, then makes the key and a dot the
        /// prefix of the keys in its value. Returns the prefix to restore after the value.
        fn enter(&mut self, len: usize) -> Result<usize, ParseError> {
            self.key_bytes = self.key_bytes.saturating_add(self.prefix.saturating_add(len));
            if let Some(limit) = self.max_key_bytes
                && self.key_bytes > limit
            {
                return Err(ParseError::TooLarge(limit));
            }
            let parent = self.prefix;
            self.prefix = self.prefix.saturating_add(len).saturating_add(1);
            Ok(parent)
        }

        fn skip_ws(&mut self) {
            let bytes = self.src.as_bytes();
            while let Some(&byte) = bytes.get(self.pos) {
                if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        fn peek(&self) -> Option<u8> {
            self.src.as_bytes().get(self.pos).copied()
        }

        fn parse_value(&mut self) -> Result<InputValue, ParseError> {
            self.skip_ws();
            match self.peek() {
                Some(b'n') => {
                    self.pos += 4;
                    Ok(InputValue::Null)
                }
                Some(b't') => {
                    self.pos += 4;
                    Ok(InputValue::Bool(true))
                }
                Some(b'f') => {
                    self.pos += 5;
                    Ok(InputValue::Bool(false))
                }
                Some(b'"') => Ok(InputValue::String(self.parse_string()?)),
                Some(b'-' | b'0'..=b'9') => Ok(InputValue::Number(self.parse_number()?)),
                Some(b'[') => self.parse_array(),
                Some(b'{') => self.parse_object(),
                _ => Err(invalid("expected value")),
            }
        }

        fn parse_string(&mut self) -> serde_json::Result<String> {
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
                    if !has_escape {
                        return Ok(self.src[start + 1..end].to_owned());
                    }
                    return serde_json::from_str(&self.src[start..self.pos]);
                }
                self.pos += 1;
            }
            Err(serde::de::Error::custom("EOF while parsing a string"))
        }

        fn parse_number(&mut self) -> serde_json::Result<InputNumber> {
            let start = self.pos;
            let bytes = self.src.as_bytes();
            while let Some(&byte) = bytes.get(self.pos) {
                if matches!(byte, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let raw = serde_json::value::RawValue::from_string(self.src[start..self.pos].to_owned())?;
            Ok(InputNumber(raw))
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
            let mut items = Vec::new();
            if self.peek() == Some(b']') {
                self.close();
                return Ok(InputValue::Array(items));
            }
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
                        return Ok(InputValue::Array(items));
                    }
                    _ => return Err(invalid("expected `,` or `]`")),
                }
            }
        }

        fn parse_object(&mut self) -> Result<InputValue, ParseError> {
            self.open()?;
            let mut map = InputObject::new();
            if self.peek() == Some(b'}') {
                self.close();
                return Ok(InputValue::Object(map));
            }
            loop {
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
                let parent = self.enter(key.len())?;
                let value = self.parse_value()?;
                self.prefix = parent;
                map.insert(key, value);
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.close();
                        return Ok(InputValue::Object(map));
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

/// Clones this input value without any [`InputValue::File`] entries, preserving exact number text.
/// Returns `None` for a file or for a non-empty list or object whose entries are all files.
pub(crate) fn without_files_value(value: &InputValue) -> Option<InputValue> {
    match value {
        InputValue::Null => Some(InputValue::Null),
        InputValue::Bool(value) => Some(InputValue::Bool(*value)),
        InputValue::Number(number) => Some(InputValue::Number(number.clone())),
        InputValue::String(text) => Some(InputValue::String(text.clone())),
        InputValue::File(_) => None,
        InputValue::Array(items) => {
            if items.is_empty() {
                return Some(InputValue::Array(Vec::new()));
            }
            let values: Vec<InputValue> = items.iter().filter_map(without_files_value).collect();
            (!values.is_empty()).then_some(InputValue::Array(values))
        }
        InputValue::Object(object) => {
            if object.is_empty() {
                return Some(InputValue::Object(InputObject::new()));
            }
            let values = without_files(object);
            (!values.is_empty()).then_some(InputValue::Object(values))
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

        match self.0 {
            InputValue::Null => serializer.serialize_unit(),
            InputValue::Bool(value) => serializer.serialize_bool(*value),
            InputValue::Number(number) => number.serialize(serializer),
            InputValue::String(text) => serializer.serialize_str(text),
            InputValue::File(_) => Err(S::Error::custom("uploaded files cannot be serialized as JSON")),
            InputValue::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&RawJsonInput(item))?;
                }
                seq.end()
            }
            InputValue::Object(object) => RawJsonObject(object).serialize(serializer),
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
        input.insert(first.clone(), InputValue::File(file));
        return;
    }

    let mut resolved = vec![first.clone()];
    let mut target = input.entry(first.clone()).or_insert_with(|| {
        if rest[0].is_empty() {
            InputValue::Array(Vec::new())
        } else {
            InputValue::Object(InputObject::new())
        }
    });

    for (index, segment) in rest.iter().enumerate() {
        let is_last = index + 1 == rest.len();
        let next_is_empty = rest.get(index + 1).is_some_and(String::is_empty);
        let new_container = || {
            if next_is_empty {
                InputValue::Array(Vec::new())
            } else {
                InputValue::Object(InputObject::new())
            }
        };

        if segment.is_empty() {
            match target {
                InputValue::Array(items) => {
                    resolved.push(items.len().to_string());
                    if is_last {
                        items.push(InputValue::File(file));
                        return;
                    }
                    items.push(new_container());
                    target = items.last_mut().expect("just pushed");
                }
                InputValue::Object(map) => {
                    let key = (0usize..)
                        .map(|n| n.to_string())
                        .find(|key| !map.contains_key(key))
                        .expect("unbounded range");
                    resolved.push(key.clone());
                    if is_last {
                        map.insert(key, InputValue::File(file));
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

        let descend_index = if let InputValue::Array(items) = &*target {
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
            let InputValue::Array(items) = target else {
                unreachable!()
            };
            target = &mut items[position];
            continue;
        }
        if let InputValue::Array(items) = target {
            let entries = std::mem::take(items)
                .into_iter()
                .enumerate()
                .map(|(position, item)| (position.to_string(), item))
                .collect();
            *target = InputValue::Object(entries);
        }

        match target {
            InputValue::Object(map) => {
                resolved.push(segment.clone());
                if is_last {
                    if map.contains_key(segment) {
                        record_conflict(conflicts, resolved);
                        return;
                    }
                    map.insert(segment.clone(), InputValue::File(file));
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
pub(crate) fn transform_object(input: &mut InputObject, transform: &dyn Fn(&mut Map<String, Value>)) {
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
    match (target, updated) {
        (InputValue::Object(object), Value::Object(updated)) => sync_json_object(object, updated),
        (InputValue::Array(items), Value::Array(updated)) => {
            let mut next = updated.into_iter();
            let mut kept = Vec::with_capacity(items.len());
            for mut item in std::mem::take(items) {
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
            *items = kept;
        }
        (InputValue::Number(number), updated) if number.to_json() == updated => {}
        (target, updated) if !target.is_file() => *target = InputValue::from(updated),
        _ => {}
    }
}

fn preserve_files(value: &mut InputValue) -> bool {
    match value {
        InputValue::File(_) => true,
        InputValue::Array(items) => {
            items.retain_mut(preserve_files);
            !items.is_empty()
        }
        InputValue::Object(object) => {
            object.retain(|_, item| preserve_files(item));
            !object.is_empty()
        }
        _ => false,
    }
}

/// The input names that always hold passwords: `Debug` redacts them, and nothing flashes them as
/// old input.
pub(crate) const PASSWORD_FIELDS: [&str; 3] = ["password", "password_confirmation", "current_password"];

pub(crate) type Transform = Arc<dyn Fn(&mut Map<String, Value>) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Transforms(Vec<Transform>);

impl Transforms {
    pub(crate) fn of(extensions: &http::Extensions) -> Option<&Self> {
        extensions.get()
    }

    pub(crate) fn push(&mut self, transform: Transform) {
        self.0.push(transform);
    }

    pub(crate) fn apply(&self, input: &mut Map<String, Value>) {
        for transform in &self.0 {
            transform(input);
        }
    }

    pub(crate) fn apply_input(&self, input: &mut InputObject) {
        if !self.0.is_empty() {
            transform_object(input, &|json| self.apply(json));
        }
    }
}

impl fmt::Debug for Transforms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Transforms").field(&self.0.len()).finish()
    }
}

pub fn parse_form(query: &str) -> Map<String, Value> {
    parse_pairs(fields(query.as_bytes()))
}

/// Parse an `application/x-www-form-urlencoded` body of at most
/// `max_fields` fields, since a field takes far more memory than the few
/// bytes it may be sent in.
pub fn parse_form_body(body: &[u8], max_fields: usize) -> Result<Map<String, Value>, Error> {
    let pairs: Vec<(String, String)> = fields(body).take(max_fields.saturating_add(1)).collect();

    if pairs.len() > max_fields {
        return Err(too_many_fields(max_fields));
    }

    Ok(parse_pairs(pairs))
}

fn fields(form: &[u8]) -> impl Iterator<Item = (String, String)> {
    url::form_urlencoded::parse(form).map(|(name, value)| (name.into_owned(), value.into_owned()))
}

pub fn too_many_fields(max_fields: usize) -> Error {
    crate::http::middleware::limits::post_too_large(format!(
        "the form has more than {max_fields} fields (`SERVER_MAX_INPUT_VARS`)"
    ))
}

pub fn parse_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Map<String, Value> {
    let mut input = Value::Object(Map::new());

    for (key, value) in pairs {
        let Some(segments) = key_segments(&key) else { continue };
        let mut segments = segments.into_iter();
        let Some(first) = segments.next().filter(|first| !first.is_empty()) else {
            continue;
        };
        insert(&mut input, first, segments, value);
    }

    let Value::Object(map) = input else {
        unreachable!("nonempty field names keep the form root an object");
    };

    map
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

fn insert(target: &mut Value, segment: String, mut rest: impl Iterator<Item = String>, value: String) {
    let next = rest.next();

    if segment.is_empty() {
        if !target.is_array() {
            *target = Value::Array(Vec::new());
        }
        let Value::Array(items) = target else { unreachable!() };

        match next {
            None => items.push(Value::String(value)),
            Some(next) => {
                let mut item = Value::Object(Map::new());
                insert(&mut item, next, rest, value);
                items.push(item);
            }
        }
        return;
    }

    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(map) = target else { unreachable!() };

    match next {
        None => {
            map.insert(segment, Value::String(value));
        }
        Some(next) => {
            let child = map.entry(segment).or_insert(Value::Null);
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
        value = match value {
            InputValue::Object(object) => object.get(segment)?,
            InputValue::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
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
            Value::Object(input),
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

        assert_eq!(Value::Object(input), json!({ "name": "Taylor" }));
    }

    #[test]
    fn keys_nested_too_deeply_are_dropped() {
        let allowed = format!("ok{}=1", "[a]".repeat(MAX_NESTING));
        let too_deep = format!("deep{}=1", "[a]".repeat(MAX_NESTING + 1));
        let input = parse_form(&format!("{allowed}&{too_deep}&name=Taylor"));

        assert!(input.contains_key("ok"));
        assert!(!input.contains_key("deep"));
        assert_eq!(input.get("name"), Some(&json!("Taylor")));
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
        // outer (5) + outer.inner (11) + outer.inner.0 (13) + outer.inner.1 (13)...
        // + sibling (7) + sibling.0 (9) + sibling.1 (9) + sibling.2 (9) = 76...
        let raw: &serde_json::value::RawValue = serde_json::from_str(json).unwrap();
        let (_, key_bytes) = from_raw_json(raw, Some(76)).unwrap();
        assert_eq!(key_bytes, 76);

        let err = from_raw_json(raw, Some(75)).unwrap_err();
        assert_eq!(err.status(), http::StatusCode::PAYLOAD_TOO_LARGE);
    }
}
