use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::BuildHasher;
use std::num::{Saturating, Wrapping};
use std::rc::Rc;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};

use super::invalid_input::{MAX_ERROR_BYTES, MAX_FAILED_FIELDS};
use super::messages::Message;
use super::{InvalidInput, Sometimes};
use crate::http::input::{InputKind, InputObject, InputValue};

const MAX_READINGS: usize = 256;
const MAX_TOTAL_READINGS: usize = MAX_READINGS * 2;

/// Why a field failed typed decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeFailure {
    /// The field was missing or `null` for a non-optional type.
    MissingOrNull,
    /// The submitted value couldn't decode into the field's Rust type.
    TypeMismatch,
}

/// One decoding failure recorded before presentation (`label` / `invalid`) is applied.
#[derive(Clone, Debug)]
pub struct DecodeError {
    pub path: Vec<String>,
    pub message: Message,
    pub kind: DecodeFailure,
}

impl DecodeError {
    pub fn key(&self) -> String {
        key(&self.path)
    }
}

/// The result of decoding request or query input before running validation rules.
#[derive(Debug)]
pub struct DecodeOutcome<T> {
    /// The decoded `T`, including when sibling fields failed and were recovered via placeholders.
    pub value: Option<T>,
    /// Unformatted decode errors in discovery order.
    pub errors: Vec<DecodeError>,
    /// Dotted paths that failed decoding, so rules skip placeholder values at those paths.
    pub failed_paths: HashMap<String, DecodeFailure>,
    /// Input-tree paths where `Password` was encountered during decoding.
    pub passwords: Vec<Vec<String>>,
}

/// The most values read, over every reading. Each reading reads the input
/// again, so a large input missing many fields would otherwise be read
/// hundreds of times. Past this limit, the fields found so far are reported. An
/// input of up to 1,024 values is never cut short.
const MAX_VALUES_READ: usize = MAX_READINGS * 1024;

/// The text a placeholder offers in place of a value that failed, one per reading. Serde reports
/// only a struct's first missing field, so a placeholder must decode for the fields after it to be
/// read. The empty text suits most types, and the rest are zero values of common types that parse
/// text: numbers and decimals, dates, timestamps, times, UUIDs, ULIDs, IP addresses, and spans. The
/// field's own error is already recorded, so a placeholder never makes input valid.
const PLACEHOLDER_TEXT: [&str; 11] = [
    "",
    "0",
    "1970-01-01",
    "1970-01-01T00:00:00Z",
    "00:00:00",
    "1970-01-01T00:00:00",
    "00000000-0000-0000-0000-000000000000",
    "00000000000000000000000000",
    "0.0.0.0",
    "::",
    "PT0S",
];

pub fn deserialize_input<T: DeserializeOwned>(input: &InputObject) -> Result<T, InvalidInput> {
    read(Slot::Object(input)).0
}

pub fn deserialize_input_passwords<T: DeserializeOwned>(
    input: &InputObject,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Object(input))
}

pub fn deserialize<T: DeserializeOwned>(value: &InputValue) -> Result<T, InvalidInput> {
    read(Slot::Value(value)).0
}

pub fn deserialize_passwords<T: DeserializeOwned>(value: &InputValue) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Value(value))
}

impl InputValue {
    /// Decodes this field using Laravel's request input conversions without running validation rules.
    ///
    /// ```
    /// use laravel::validation::InputValue;
    /// use serde::Deserialize;
    /// use serde_json::json;
    ///
    /// #[derive(Deserialize)]
    /// struct Item {
    ///     quantity: u32,
    /// }
    ///
    /// let value = InputValue::from(json!({ "quantity": "3" }));
    /// let item = value.deserialize::<Item>().unwrap();
    ///
    /// assert_eq!(item.quantity, 3);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first decoding error as a message you can pass to [`Field::reject`](super::Field::reject).
    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T, Message> {
        first_error(decode_slot::<T>(Slot::Value(self), DecodeMode::SingleError)).0
    }
}

pub fn deserialize_value_with_passwords<T: DeserializeOwned>(
    value: &InputValue,
) -> (Result<T, Message>, Vec<Vec<String>>) {
    first_error(decode_slot::<T>(Slot::Value(value), DecodeMode::AllErrors))
}

fn first_error<T>(outcome: DecodeOutcome<T>) -> (Result<T, Message>, Vec<Vec<String>>) {
    let passwords = outcome.passwords;
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), passwords);
    }
    let error = outcome
        .errors
        .into_iter()
        .next()
        .map_or_else(|| Message::rule("invalid"), |error| error.message);
    (Err(error), passwords)
}

pub fn decode_for_validation<T: DeserializeOwned>(input: &InputObject) -> DecodeOutcome<T> {
    decode_slot(Slot::Object(input), DecodeMode::RecoverValue)
}

pub fn deserialize_key<K: DeserializeOwned>(key: &str) -> Result<K, Failure> {
    check_special_key::<K>(key)?;
    K::deserialize(Key(key))
}

/// The `Wrapper<` prefix of each type name that [`is_wrapped_target`] looks through.
static WRAPPER_PREFIXES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    [
        std::any::type_name::<std::marker::PhantomData<()>>(),
        std::any::type_name::<Option<()>>(),
        std::any::type_name::<Box<()>>(),
        std::any::type_name::<std::sync::Arc<()>>(),
        std::any::type_name::<std::rc::Rc<()>>(),
        std::any::type_name::<Cell<()>>(),
        std::any::type_name::<RefCell<()>>(),
        std::any::type_name::<std::sync::Mutex<()>>(),
        std::any::type_name::<std::sync::RwLock<()>>(),
        std::any::type_name::<Wrapping<()>>(),
        std::any::type_name::<Saturating<()>>(),
        std::any::type_name::<std::borrow::Cow<'static, ()>>(),
        std::any::type_name::<Sometimes<()>>(),
    ]
    .into_iter()
    .filter_map(|example| example.find('<').map(|open| &example[..=open]))
    .collect()
});

thread_local! {
    /// Answers of [`is_wrapped_target`], keyed by the addresses of its two `'static` names: the
    /// answer depends only on those names, and deserializing asks the same few pairs for every value.
    static WRAPPED_TARGETS: RefCell<HashMap<NamePair, bool>> = RefCell::new(HashMap::new());
}

/// The address and length of a type name and of a target name.
type NamePair = (usize, usize, usize, usize);

fn is_wrapped_target<T>(target: &'static str) -> bool {
    let name = std::any::type_name::<T>();
    let key = (
        name.as_ptr() as usize,
        name.len(),
        target.as_ptr() as usize,
        target.len(),
    );
    if let Some(answer) = WRAPPED_TARGETS.with_borrow(|answers| answers.get(&key).copied()) {
        return answer;
    }
    let answer = is_wrapped_name(name, target);
    WRAPPED_TARGETS.with_borrow_mut(|answers| answers.insert(key, answer));
    answer
}

fn is_wrapped_name(mut name: &str, target: &str) -> bool {
    fn peel_prefix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
        let inner = name.strip_prefix(prefix)?.strip_suffix('>')?;
        if let Some((_, rest)) = inner.split_once(',')
            && inner.trim_start().starts_with('\'')
        {
            return Some(rest.trim());
        }
        Some(inner.trim())
    }

    loop {
        if name == target {
            return true;
        }
        match WRAPPER_PREFIXES.iter().find_map(|prefix| peel_prefix(name, prefix)) {
            Some(inner) => name = inner,
            None => return false,
        }
    }
}

fn is_decimal_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::numeric::Decimal>())
        || is_wrapped_target::<T>(crate::numeric::bigdecimal_type_name())
}

fn is_password_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::hash::Password>())
}

fn is_decimal_output<T>() -> bool {
    let name = std::any::type_name::<T>();
    name == std::any::type_name::<crate::numeric::Decimal>() || name == crate::numeric::bigdecimal_type_name()
}

fn check_special_slot<T>(slot: Slot<'_>) -> Result<(), Failure> {
    if is_decimal_target::<T>()
        && let Slot::Value(value) = slot
    {
        match value.kind() {
            InputKind::String(text) if crate::numeric::validate_decimal_text(text).is_err() => {
                return Err(Failure::new(Kind::Invalid));
            }
            InputKind::Number(number) if crate::numeric::validate_decimal_text(number.as_str()).is_err() => {
                return Err(Failure::new(Kind::Invalid));
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_special_key<K>(key: &str) -> Result<(), Failure> {
    if is_decimal_target::<K>() && crate::numeric::validate_decimal_text(key).is_err() {
        return Err(Failure::new(Kind::Invalid));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeMode {
    /// Stop after the first reading for callers that only report one error.
    SingleError,
    /// Collect all decode errors and password paths, discarding `T` once any error occurs.
    AllErrors,
    /// Collect all decode errors and build a recovered `T` with placeholders for sibling rule checks.
    RecoverValue,
}

fn read<T: DeserializeOwned>(slot: Slot<'_>) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    let outcome = decode_slot::<T>(slot, DecodeMode::AllErrors);
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), outcome.passwords);
    }
    let mut invalid = InvalidInput::new();
    for error in outcome.errors {
        if invalid.is_full() {
            break;
        }
        let field = key(&error.path);
        let message = error.message.default_message(&field);
        invalid.add(field, message);
    }
    (Err(invalid), outcome.passwords)
}

fn decode_slot<T: DeserializeOwned>(slot: Slot<'_>, mode: DecodeMode) -> DecodeOutcome<T> {
    let mut value = None;
    let (completed, errors, failed_paths, passwords) = read_with(slot, mode, &mut |input, probe| {
        check_special_slot::<T>(input.slot)?;
        let decoded = T::deserialize(input)?;
        if !probe {
            value = Some(decoded);
        }
        Ok(())
    });

    DecodeOutcome {
        value: completed
            .then(|| value.unwrap_or_else(|| unreachable!("a reading that succeeds deserialized the value"))),
        errors,
        failed_paths,
        passwords,
    }
}

/// Read the input with `deserialize` until a reading succeeds or a failure can't be worked around.
/// It names no type to read, so it compiles once for every type.
fn read_with(
    slot: Slot<'_>,
    mode: DecodeMode,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
) -> (bool, Vec<DecodeError>, HashMap<String, DecodeFailure>, Vec<Vec<String>>) {
    let texts = RefCell::new(HashMap::new());
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let mut failed_hashes: HashSet<u64> = HashSet::new();
    let mut hasher: Option<RandomState> = None;
    let mut password_paths: Vec<Vec<String>> = Vec::new();
    let values_read = Cell::new(0);
    let lists = RefCell::new(HashMap::new());
    let raw_values = RefCell::new(HashMap::new());
    let settled = RefCell::new(HashMap::new());
    let mut unskippable: HashSet<SlotKey> = HashSet::new();
    let mut total_readings = 0;
    let mut final_pass = false;

    loop {
        total_readings += 1;
        let skip_settled = !final_pass && !failed.is_empty();
        let probe = !final_pass && mode == DecodeMode::AllErrors && !failed.is_empty();
        let record_settled = mode != DecodeMode::SingleError && !final_pass;
        let state = State {
            errors: RefCell::new(Vec::new()),
            error_fields: RefCell::new(HashSet::new()),
            error_bytes: Cell::new(0),
            failed_paths: RefCell::new(IndexMap::new()),
            texts: &texts,
            served: RefCell::new(None),
            password_paths: RefCell::new(Vec::new()),
            failed: &failed,
            failed_hashes: &failed_hashes,
            hasher: hasher.as_ref(),
            values_read: &values_read,
            lists: &lists,
            raw_values: &raw_values,
            settled: &settled,
            unskippable: &unskippable,
            skipped_seqs: RefCell::new(Vec::new()),
            skip_settled,
            record_settled,
        };
        let input = Input {
            slot,
            path: Path::default(),
            mismatched_ancestor: None,
            state: &state,
        };

        let reading = deserialize(input, probe);
        record_direct_passwords(state.password_paths.into_inner(), &mut password_paths);

        let skipped_seqs = state.skipped_seqs.into_inner();
        let failure = match reading {
            Ok(()) => {
                let errors = state.errors.into_inner();
                let failed_paths = state.failed_paths.into_inner().into_iter().collect();
                if !skipped_seqs.is_empty() && (mode == DecodeMode::RecoverValue || errors.is_empty()) {
                    final_pass = true;
                    continue;
                }
                if probe && errors.is_empty() {
                    final_pass = true;
                    continue;
                }
                return (!probe && skipped_seqs.is_empty(), errors, failed_paths, password_paths);
            }
            Err(failure) => failure,
        };

        let served = state.served.into_inner();
        let mut errors = state.errors.into_inner();
        let error_fields = state.error_fields.into_inner();
        let error_bytes = state.error_bytes.get();
        let mut failed_paths: HashMap<String, DecodeFailure> = state.failed_paths.into_inner().into_iter().collect();
        let skip_immediately = matches!(failure.kind, Kind::Duplicate);
        let (path, message, kind) = failure.resolve();

        // A custom sequence visitor, or a parent, may reject a shortened sequence, so read again...
        // without skipping those sequences rather than record a bogus error...
        if !skipped_seqs.is_empty() {
            let mut disabled = false;
            for (seq_key, seq_path) in &skipped_seqs {
                if seq_path.starts_with(&path) && unskippable.insert(*seq_key) {
                    disabled = true;
                }
            }
            if disabled {
                continue;
            }
        }

        let under_skipped = failed
            .iter()
            .any(|(failed, entry)| entry.skip && path.starts_with(failed));
        let can_read_again = mode != DecodeMode::SingleError
            && !final_pass
            && !path.is_empty()
            && !under_skipped
            && error_bytes < MAX_ERROR_BYTES
            && failed.len() < MAX_READINGS
            && total_readings < MAX_TOTAL_READINGS
            && values_read.get() < MAX_VALUES_READ;

        match failed.get_mut(&path) {
            None if can_read_again => {
                let (message, kind) = errors
                    .iter()
                    .find(|error| error.path == path)
                    .map_or((message, kind), |error| (error.message.clone(), error.kind));
                let hasher = hasher.get_or_insert_with(RandomState::new);
                failed_hashes.insert(path_hash(hasher, &path));
                failed.insert(
                    path,
                    Failed {
                        message,
                        kind,
                        attempt: 0,
                        skip: skip_immediately,
                    },
                );
            }
            Some(entry) if !entry.skip && mode != DecodeMode::SingleError && !final_pass => {
                let alternatives = served
                    .filter(|(at, _)| *at == path)
                    .map_or(1, |(_, alternatives)| alternatives);
                if entry.attempt + 1 < alternatives
                    && total_readings < MAX_TOTAL_READINGS
                    && values_read.get() < MAX_VALUES_READ
                {
                    entry.attempt += 1;
                } else {
                    entry.skip = true;
                }
            }
            entry => {
                let (message, kind) = entry.map_or((message, kind), |entry| (entry.message.clone(), entry.kind));
                let reported = (0..=path.len()).any(|len| error_fields.contains(&key(&path[..len])));
                let has_room = error_fields.is_empty()
                    || (error_bytes < MAX_ERROR_BYTES && error_fields.len() < MAX_FAILED_FIELDS);
                if !reported && has_room {
                    let field_key = key(&path);
                    failed_paths.entry(field_key).or_insert(kind);
                    errors.push(DecodeError { path, message, kind });
                }
                return (false, errors, failed_paths, password_paths);
            }
        }
    }
}

fn record_direct_passwords(paths: Vec<Vec<String>>, out: &mut Vec<Vec<String>>) {
    for path in paths {
        if !path.is_empty() && !out.contains(&path) {
            out.push(path);
        }
    }
}

struct Failed {
    message: Message,
    kind: DecodeFailure,
    /// Which placeholder the next reading offers in place of the value.
    attempt: usize,
    /// Whether the next reading leaves the value out, once no placeholder decodes.
    skip: bool,
}

type SlotKey = usize;

#[derive(Default)]
struct SettledSeq {
    /// Number of leading elements already decoded completely in an earlier reading.
    count: usize,
    /// Decode errors recorded while decoding those elements, replayed when skipped.
    errors: Vec<DecodeError>,
    /// Failed-path entries recorded while decoding those elements, replayed when skipped.
    failed_paths: Vec<(String, DecodeFailure)>,
}

struct State<'f> {
    errors: RefCell<Vec<DecodeError>>,
    error_fields: RefCell<HashSet<String>>,
    error_bytes: Cell<usize>,
    failed_paths: RefCell<IndexMap<String, DecodeFailure>>,
    /// The [`PLACEHOLDER_TEXT`] that first decoded each type, by its name, for every reading.
    texts: &'f RefCell<HashMap<&'static str, usize>>,
    /// The last placeholder a type read, by its path, and how many values it can offer.
    served: RefCell<Option<(Vec<String>, usize)>>,
    /// Input-tree paths where `Password` was deserialized during this reading.
    password_paths: RefCell<Vec<Vec<String>>>,
    failed: &'f IndexMap<Vec<String>, Failed>,
    /// Running hashes of paths in `failed`, so retry readings skip `Path::to_vec` on non-matches.
    failed_hashes: &'f HashSet<u64>,
    /// Present only on retry readings (`!failed.is_empty()`), so happy-path decodes do zero hashing.
    hasher: Option<&'f RandomState>,
    values_read: &'f Cell<usize>,
    /// Each object's entry positions in index order, or `None` when it isn't a list, sorted once
    /// for all readings.
    lists: &'f RefCell<HashMap<*const InputObject, Option<Rc<[usize]>>>>,
    /// Serialized JSON for each `RawValue` slot, computed once for all readings.
    raw_values: &'f RefCell<HashMap<SlotKey, Option<Rc<str>>>>,
    /// Leading settled elements per sequence slot, skipped on intermediate discovery passes.
    settled: &'f RefCell<HashMap<SlotKey, SettledSeq>>,
    /// Sequences whose visitor rejected a shortened sequence and must always be read in full.
    unskippable: &'f HashSet<SlotKey>,
    /// Sequences skipped in this reading, with their paths, to detect shortened-sequence rejections.
    skipped_seqs: RefCell<Vec<(SlotKey, Vec<String>)>>,
    skip_settled: bool,
    record_settled: bool,
}

impl State<'_> {
    fn list_order(&self, map: &InputObject) -> Option<Rc<[usize]>> {
        self.lists
            .borrow_mut()
            .entry(std::ptr::from_ref(map))
            .or_insert_with(|| {
                let mut order: Vec<(usize, usize)> = map
                    .keys()
                    .enumerate()
                    .map(|(position, key)| super::parse_list_index(key).map(|index| (index, position)))
                    .collect::<Option<Vec<_>>>()?;
                order.sort_unstable();
                Some(order.into_iter().map(|(_, position)| position).collect())
            })
            .clone()
    }

    fn raw_value(&self, slot: Slot<'_>) -> Option<Rc<str>> {
        let Some(key) = slot_key(slot) else {
            return Some(Rc::from("null"));
        };
        let raw = self
            .raw_values
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| match slot {
                Slot::Value(value) => crate::http::input::to_raw_json_string(value).map(Rc::<str>::from),
                Slot::Object(map) => crate::http::input::object_to_raw_json_string(map).map(Rc::<str>::from),
                Slot::Placeholder(_) => Some(Rc::from("null")),
            })
            .clone()?;
        let weight = raw.len() / 64;
        if weight > 0 {
            self.values_read.set(self.values_read.get() + weight);
        }
        Some(raw)
    }

    fn skip_settled_seq(&self, seq: SlotKey, path: &Path<'_>) -> usize {
        if !self.skip_settled || self.unskippable.contains(&seq) {
            return 0;
        }
        let settled = self.settled.borrow();
        let Some(entry) = settled.get(&seq) else {
            return 0;
        };
        if entry.count == 0 {
            return 0;
        }
        {
            let mut failed_paths = self.failed_paths.borrow_mut();
            for (field, kind) in &entry.failed_paths {
                failed_paths.entry(field.clone()).or_insert(*kind);
            }
        }
        if !entry.errors.is_empty() {
            let mut fields = self.error_fields.borrow_mut();
            let mut errors = self.errors.borrow_mut();
            for error in &entry.errors {
                let field = error.key();
                if self.has_error_room(&fields, &field) {
                    self.error_bytes
                        .set(self.error_bytes.get().saturating_add(Self::error_weight(&field)));
                    fields.insert(field);
                    errors.push(error.clone());
                }
            }
        }
        self.skipped_seqs.borrow_mut().push((seq, path.to_vec()));
        entry.count
    }

    fn error_weight(field: &str) -> usize {
        field.len().saturating_mul(2).saturating_add(32)
    }

    fn has_error_room(&self, fields: &HashSet<String>, field: &str) -> bool {
        if fields.is_empty() {
            return true;
        }
        if self.error_bytes.get() >= MAX_ERROR_BYTES {
            return false;
        }
        fields.contains(field) || fields.len() < MAX_FAILED_FIELDS
    }

    fn commit_settled(
        &self,
        seq: SlotKey,
        initial_count: usize,
        count: usize,
        errors: Vec<DecodeError>,
        failed_paths: Vec<(String, DecodeFailure)>,
    ) {
        if count <= initial_count {
            return;
        }
        let mut settled = self.settled.borrow_mut();
        let entry = settled.entry(seq).or_default();
        if entry.count == initial_count {
            entry.count = count;
            entry.errors.extend(errors);
            entry.failed_paths.extend(failed_paths);
        }
    }

    fn record(&self, path: &[String], message: &Message, kind: DecodeFailure) {
        let field = key(path);
        self.failed_paths.borrow_mut().entry(field.clone()).or_insert(kind);
        let mut fields = self.error_fields.borrow_mut();
        if !self.has_error_room(&fields, &field) {
            return;
        }
        self.error_bytes
            .set(self.error_bytes.get().saturating_add(Self::error_weight(&field)));
        fields.insert(field);
        self.errors.borrow_mut().push(DecodeError {
            path: path.to_vec(),
            message: message.clone(),
            kind,
        });
    }

    fn record_password(&self, path: &[String]) {
        if path.is_empty() {
            return;
        }
        let mut paths = self.password_paths.borrow_mut();
        if !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_vec());
        }
    }

    fn failed(&self, path: &[String]) -> Option<&Failed> {
        self.failed.get(path)
    }

    /// The earlier failure at `path`, without building its segments unless its running hash matches.
    fn failed_path(&self, path: &Path<'_>) -> Option<&Failed> {
        if self.failed.is_empty() || !self.failed_hashes.contains(&path.hash()) {
            return None;
        }
        self.failed(&path.to_vec())
    }

    /// The earlier failure of `parent`'s `field`, without building its path unless its hash matches.
    fn failed_field(&self, parent: &Input<'_, '_>, field: &str) -> Option<&Failed> {
        let hasher = self.hasher?;
        if !self
            .failed_hashes
            .contains(&segment_hash(hasher, parent.path.hash(), field))
        {
            return None;
        }
        self.failed(&path_of(parent, field))
    }

    /// The [`PLACEHOLDER_TEXT`] a placeholder's `attempt` offers `target`: on the first attempt, the
    /// text that first decoded the type, so each later value of it costs no extra reading.
    fn placeholder_text(&self, target: &'static str, attempt: usize) -> usize {
        match attempt {
            0 => self.texts.borrow().get(target).copied().unwrap_or(0),
            attempt => attempt.min(PLACEHOLDER_TEXT.len() - 1),
        }
    }
}

fn segment_hash(hasher: &RandomState, parent: u64, segment: &str) -> u64 {
    hasher.hash_one((parent, segment))
}

fn path_hash(hasher: &RandomState, path: &[String]) -> u64 {
    path.iter()
        .fold(0, |parent, segment| segment_hash(hasher, parent, segment))
}

fn slot_key(slot: Slot<'_>) -> Option<SlotKey> {
    match slot {
        Slot::Value(value) => Some(std::ptr::from_ref(value) as usize),
        Slot::Object(map) => Some(std::ptr::from_ref(map) as usize),
        Slot::Placeholder(_) => None,
    }
}

fn key(path: &[String]) -> String {
    if path.is_empty() {
        "input".to_owned()
    } else {
        path.join(".")
    }
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Value(&'a InputValue),
    Object(&'a InputObject),
    /// A stand-in for a value that failed, with its attempt: the index into [`PLACEHOLDER_TEXT`].
    Placeholder(usize),
}

#[derive(Clone, Copy)]
enum SegmentName<'a> {
    Key(&'a str),
    Index(usize),
}

impl SegmentName<'_> {
    fn hash_with(self, hasher: &RandomState, parent: u64) -> u64 {
        match self {
            Self::Key(name) => segment_hash(hasher, parent, name),
            Self::Index(index) => {
                let mut buf = [0u8; 20];
                let text = format_usize(&mut buf, index);
                segment_hash(hasher, parent, text)
            }
        }
    }

    fn to_string_owned(self) -> String {
        match self {
            Self::Key(name) => name.to_owned(),
            Self::Index(index) => index.to_string(),
        }
    }
}

fn format_usize(buf: &mut [u8; 20], mut value: usize) -> &str {
    if value == 0 {
        return "0";
    }
    let mut pos = buf.len();
    while value > 0 {
        pos -= 1;
        buf[pos] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    std::str::from_utf8(&buf[pos..]).expect("ASCII decimal digits")
}

/// A value's path in the input, sharing its parent's segments and holding the leaf segment inline
/// so iterating a sequence or map's leaf elements does zero heap allocations on the happy path.
#[derive(Clone, Default)]
struct Path<'a> {
    parent: Option<Rc<Segment<'a>>>,
    tail: Option<SegmentName<'a>>,
    len: usize,
    hash: u64,
}

struct Segment<'a> {
    parent: Option<Rc<Segment<'a>>>,
    name: SegmentName<'a>,
}

impl<'a> Path<'a> {
    /// Materializes this path as a shared parent node once before iterating a container's children.
    fn as_parent_rc(&self) -> Option<Rc<Segment<'a>>> {
        let Some(tail) = self.tail else {
            return self.parent.clone();
        };
        Some(Rc::new(Segment {
            parent: self.parent.clone(),
            name: tail,
        }))
    }

    fn with_parent(
        parent: Option<Rc<Segment<'a>>>,
        parent_len: usize,
        parent_hash: u64,
        name: SegmentName<'a>,
        hasher: Option<&RandomState>,
    ) -> Self {
        let hash = hasher.map_or(0, |hasher| name.hash_with(hasher, parent_hash));
        Self {
            parent,
            tail: Some(name),
            len: parent_len + 1,
            hash,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn hash(&self) -> u64 {
        self.hash
    }

    fn to_vec(&self) -> Vec<String> {
        let mut names = Vec::with_capacity(self.len);
        if let Some(tail) = self.tail {
            names.push(tail.to_string_owned());
        }
        let mut next = &self.parent;
        while let Some(segment) = next {
            names.push(segment.name.to_string_owned());
            next = &segment.parent;
        }
        names.reverse();
        names
    }
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Path<'a>,
    /// Prefix length of `path` whose shape mismatched and fell back to placeholders.
    mismatched_ancestor: Option<usize>,
    state: &'s State<'s>,
}

impl<'a> Input<'a, '_> {
    fn child_with_parent(&self, parent_rc: Option<Rc<Segment<'a>>>, segment: SegmentName<'a>, slot: Slot<'a>) -> Self {
        self.state.values_read.set(self.state.values_read.get() + 1);

        Input {
            slot,
            path: Path::with_parent(parent_rc, self.path.len(), self.path.hash(), segment, self.state.hasher),
            mismatched_ancestor: self.mismatched_ancestor,
            state: self.state,
        }
    }

    /// How many entries an object that holds a list has, and the entries in index order from
    /// `start`, since form fields may number entries in any order.
    fn list_entries_from(
        &self,
        start: usize,
    ) -> Option<(usize, impl Iterator<Item = (SegmentName<'a>, &'a InputValue)> + use<'a>)> {
        let map = match self.slot {
            Slot::Value(value) => value.as_object()?,
            Slot::Object(map) => map,
            Slot::Placeholder(_) => return None,
        };
        let order = self.state.list_order(map)?;
        let start = start.min(order.len());
        let entries = (start..order.len())
            .filter_map(move |at| map.get_index(order[at]))
            .map(|(key, item)| (SegmentName::Key(key.as_str()), item));
        Some((map.len(), entries))
    }

    fn mismatch(&self, message: Message) {
        let (message, kind) = match self.slot {
            Slot::Value(value) if value.is_null() => (Message::rule("required"), DecodeFailure::MissingOrNull),
            _ => (message, DecodeFailure::TypeMismatch),
        };
        self.state.record(&self.path.to_vec(), &message, kind);
    }

    fn placeholder(self) -> Self {
        let mismatched_ancestor = self
            .mismatched_ancestor
            .or_else(|| (!matches!(self.slot, Slot::Placeholder(_))).then_some(self.path.len()));
        Input {
            slot: Slot::Placeholder(0),
            mismatched_ancestor,
            ..self
        }
    }

    /// Record that this placeholder offers the type one of `alternatives` values.
    fn serve(&self, alternatives: usize) {
        *self.state.served.borrow_mut() = Some((self.path.to_vec(), alternatives));
    }

    fn record_password(&self) {
        let path = self.path.to_vec();
        let path = match self.mismatched_ancestor {
            Some(ancestor) => &path[..ancestor],
            None => &path,
        };
        self.state.record_password(path);
    }

    fn read_float(&self) -> f64 {
        let read = match self.slot {
            Slot::Placeholder(_) => Some(0.0),
            Slot::Value(value) => match value.kind() {
                InputKind::Number(number) => number.as_f64(),
                InputKind::String(text) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
                _ => None,
            },
            Slot::Object(_) => None,
        };
        read.unwrap_or_else(|| {
            self.mismatch(Message::rule("numeric").implied_by_type());
            0.0
        })
    }

    fn visit_tracked_seq<V, I>(
        &self,
        visitor: V,
        entries: I,
        seq_key: Option<SlotKey>,
        start: usize,
    ) -> Result<V::Value, Failure>
    where
        V: Visitor<'a>,
        I: Iterator<Item = (SegmentName<'a>, &'a InputValue)>,
    {
        let items = match seq_key {
            Some(key) if self.state.record_settled => Items::tracked(self, entries, key, start),
            _ => Items::new(self, entries),
        };
        self.at(visitor.visit_seq(items))
    }

    fn at<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|failure| failure.at_path(&self.path))
    }
}

macro_rules! integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(attempt) => {
                        self.serve(2);
                        Some(Ok(if attempt == 0 { 0 } else { 1 }))
                    }
                    Slot::Value(value) => match value.kind() {
                        InputKind::Number(number) => {
                            number.as_i128()
                                .map(|number| <$kind>::try_from(number).map_err(|_| ()))
                                .or_else(|| number.as_u128().map(|number| <$kind>::try_from(number).map_err(|_| ())))
                        }
                        InputKind::String(text) => match text.trim().parse::<$kind>() {
                            Ok(value) => Some(Ok(value)),
                            Err(error) if matches!(
                                error.kind(),
                                std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                            ) => Some(Err(())),
                            Err(_) => None,
                        },
                        _ => None,
                    },
                    Slot::Object(_) => None,
                };

                let value = match read {
                    Some(Ok(value)) => value,
                    Some(Err(_)) => {
                        self.mismatch(
                            Message::rule("between")
                                .with("min", <$kind>::MIN.to_string())
                                .with("max", <$kind>::MAX.to_string())
                                .implied_by_type(),
                        );
                        0
                    }
                    None => {
                        self.mismatch(Message::rule("integer").implied_by_type());
                        0
                    }
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Input<'a, '_> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let value = match self.slot {
            Slot::Value(value) => value,
            Slot::Object(map) => {
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
            Slot::Placeholder(_) => return self.at(visitor.visit_unit()),
        };

        let result = match value.kind() {
            InputKind::Null => visitor.visit_unit(),
            InputKind::Bool(value) => visitor.visit_bool(value),
            InputKind::Number(number) => {
                // Decimal's deserialize_any has no exact-number hint, so keep its text out of the float visitor.
                if is_decimal_output::<V::Value>() {
                    if crate::numeric::validate_decimal_text(number.as_str()).is_err() {
                        Err(Failure::new(Kind::Invalid))
                    } else {
                        visitor.visit_str(number.as_str())
                    }
                } else if let Some(value) = number.as_u64() {
                    visitor.visit_u64(value)
                } else if let Some(value) = number.as_i64() {
                    visitor.visit_i64(value)
                } else if let Some(value) = number.as_f64().filter(|value| value.is_finite()) {
                    visitor.visit_f64(value)
                } else {
                    Err(de::Error::custom("JSON number exceeds the finite numeric range"))
                }
            }
            InputKind::File(_) => {
                self.mismatch(Message::rule("invalid"));
                visitor.visit_borrowed_str("")
            }
            InputKind::String(text) => {
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    Err(Failure::new(Kind::Invalid))
                } else {
                    visitor.visit_borrowed_str(text)
                }
            }
            InputKind::Array(items) => {
                let items = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (SegmentName::Index(index), item));
                return self.at(visitor.visit_seq(Items::new(&self, items)));
            }
            InputKind::Object(map) => {
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
        };
        self.at(result)
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let read = match self.slot {
            Slot::Placeholder(_) => Some(false),
            Slot::Value(value) => super::presence::parse_bool(value),
            Slot::Object(_) => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("boolean").implied_by_type());
            false
        });
        self.at(visitor.visit_bool(value))
    }

    integer! {
        deserialize_i8 => i8, visit_i8;
        deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32;
        deserialize_i64 => i64, visit_i64;
        deserialize_i128 => i128, visit_i128;
        deserialize_u8 => u8, visit_u8;
        deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32;
        deserialize_u64 => u64, visit_u64;
        deserialize_u128 => u128, visit_u128;
    }

    fn deserialize_f32<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        #[expect(clippy::cast_possible_truncation, reason = "an `f32` asked for one")]
        let value = self.read_float() as f32;
        let value = if value.is_finite() {
            value
        } else {
            self.mismatch(Message::rule("finite").implied_by_type());
            0.0
        };
        self.at(visitor.visit_f32(value))
    }

    fn deserialize_f64<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let value = self.read_float();
        let value = if value.is_finite() {
            value
        } else {
            self.mismatch(Message::rule("finite").implied_by_type());
            0.0
        };
        self.at(visitor.visit_f64(value))
    }

    fn deserialize_char<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let mut chars = match self.slot {
            Slot::Value(value) => value.as_str().map(str::chars),
            _ => None,
        };
        let read = match chars.as_mut().map(|chars| (chars.next(), chars.next())) {
            Some((Some(char), None)) => Some(char),
            _ if matches!(self.slot, Slot::Placeholder(_)) => Some(' '),
            _ => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("character").implied_by_type());
            ' '
        });
        self.at(visitor.visit_char(value))
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(value) if value.is_string() => {
                let text = value.as_str().expect("checked is_string");
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    return Err(Failure::new(Kind::Invalid).at_path(&self.path));
                }
                self.at(visitor.visit_borrowed_str(text))
            }
            Slot::Placeholder(attempt) => {
                self.serve(PLACEHOLDER_TEXT.len());
                let target = std::any::type_name::<V::Value>();
                let text = self.state.placeholder_text(target, attempt);
                let value = visitor.visit_borrowed_str(PLACEHOLDER_TEXT[text]);
                if value.is_ok() {
                    self.state.texts.borrow_mut().entry(target).or_insert(text);
                }
                self.at(value)
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("string").implied_by_type());
                self.at(visitor.visit_borrowed_str(""))
            }
        }
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(value) if value.is_string() => {
                let text = value.as_str().expect("checked is_string");
                self.at(visitor.visit_borrowed_bytes(text.as_bytes()))
            }
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_password_target::<V::Value>() {
            self.record_password();
        }
        check_special_slot::<V::Value>(self.slot).map_err(|failure| failure.at_path(&self.path))?;
        match self.slot {
            Slot::Value(value) if value.is_null() => self.at(visitor.visit_none()),
            Slot::Placeholder(_) => self.at(visitor.visit_none()),
            Slot::Value(_) | Slot::Object(_) => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let is_null_or_placeholder = match self.slot {
            Slot::Value(value) => value.is_null(),
            Slot::Placeholder(_) => true,
            Slot::Object(_) => false,
        };
        if !is_null_or_placeholder {
            self.mismatch(Message::rule("invalid"));
        }
        self.at(visitor.visit_unit())
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        if name == crate::http::upload::UPLOADED_FILE_NEWTYPE {
            return match self.slot {
                Slot::Value(value) => match value.kind() {
                    InputKind::File(file) => self.at(crate::http::upload::with_decoding_file(file.clone(), || {
                        visitor.visit_unit()
                    })),
                    InputKind::Null => Err(Failure::new(Kind::Required).at_path(&self.path)),
                    _ => Err(Failure::new(Kind::Invalid).at_path(&self.path)),
                },
                _ => Err(Failure::new(Kind::Invalid).at_path(&self.path)),
            };
        }
        if name == crate::hash::PASSWORD_NEWTYPE {
            self.record_password();
            if let Slot::Value(value) = self.slot
                && let Some(text) = value.as_str()
                && text.len() > crate::hash::MAX_PASSWORD_BYTES
            {
                self.mismatch(Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()));
            }
            return visitor.visit_newtype_struct(self);
        }
        if name == "$serde_json::private::RawValue" {
            let raw = self
                .state
                .raw_value(self.slot)
                .ok_or_else(|| Failure::new(Kind::Invalid).at_path(&self.path))?;
            return self.at(visitor.visit_map(RawValueEntry(Some(raw))));
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let seq_key = slot_key(self.slot);
        let start = seq_key.map_or(0, |key| self.state.skip_settled_seq(key, &self.path));
        if let Some((_, entries)) = self.list_entries_from(start) {
            return self.visit_tracked_seq(visitor, entries, seq_key, start);
        }
        match self.slot {
            Slot::Value(value) if value.is_array() => {
                let items = value.as_array().expect("checked is_array");
                let entries = items
                    .get(start..)
                    .unwrap_or(&[])
                    .iter()
                    .enumerate()
                    .map(move |(offset, item)| (SegmentName::Index(start + offset), item));
                self.visit_tracked_seq(visitor, entries, seq_key, start)
            }
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Items::new(&self, std::iter::empty()))),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Items::new(&placeholder, std::iter::empty())))
            }
        }
    }

    fn deserialize_tuple<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        if let Some((count, entries)) = self.list_entries_from(0) {
            if count > len {
                self.mismatch(Message::rule("invalid"));
            }
            return self.at(visitor.visit_seq(Items::new(&self, entries)));
        }
        match self.slot {
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Placeholders::new(&self, len))),
            Slot::Value(value) if value.is_array() => {
                let items = value.as_array().expect("checked is_array");
                if items.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let items = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (SegmentName::Index(index), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Placeholders::new(&placeholder, len)))
            }
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_struct("", &[], visitor)
    }

    fn deserialize_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        let map = match self.slot {
            Slot::Value(value) => value.as_object(),
            Slot::Object(map) => Some(map),
            Slot::Placeholder(_) => {
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::placeholder(&self, fields, &last_key)));
            }
        };
        if let Some(map) = map {
            let last_key = Cell::new(None);
            match visitor.visit_map(Fields::new(&self, map, fields, &last_key)) {
                Ok(value) => Ok(value),
                Err(failure) if matches!(failure.kind, Kind::Duplicate) => {
                    let path = match last_key.get() {
                        Some(key) => path_of(&self, key),
                        None => self.path.to_vec(),
                    };
                    Err(failure.at(&path))
                }
                Err(failure) => Err(failure.at_path(&self.path)),
            }
        } else {
            self.mismatch(Message::rule("array").implied_by_type());
            let placeholder = self.placeholder();
            let last_key = Cell::new(None);
            placeholder.at(visitor.visit_map(Fields::placeholder(&placeholder, fields, &last_key)))
        }
    }

    fn deserialize_enum<V: Visitor<'a>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        // Input fields hold only fieldless enums, which `Enum` derives, so a variant is its name.
        let variant = match self.slot {
            Slot::Value(value) if value.is_string() => value.as_str().expect("checked is_string"),
            Slot::Placeholder(_) => variants.first().copied().unwrap_or_default(),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("invalid"));
                variants.first().copied().unwrap_or_default()
            }
        };
        self.at(visitor.visit_enum(Variant(variant)))
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }
}

struct SeqTracker {
    key: SlotKey,
    initial_count: usize,
    count: usize,
    errors: Vec<DecodeError>,
    failed_paths: Vec<(String, DecodeFailure)>,
}

impl SeqTracker {
    fn record_element(&mut self, state: &State<'_>, err_start: usize, fp_start: usize) {
        let errors = state.errors.borrow();
        if err_start < errors.len() {
            self.errors.extend_from_slice(&errors[err_start..]);
        }
        let failed_paths = state.failed_paths.borrow();
        for index in fp_start..failed_paths.len() {
            if let Some((field, kind)) = failed_paths.get_index(index) {
                self.failed_paths.push((field.clone(), *kind));
            }
        }
        self.count += 1;
    }
}

struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    parent_rc: Option<Rc<Segment<'a>>>,
    items: I,
    tracker: Option<SeqTracker>,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
        Self {
            parent,
            parent_rc: parent.path.as_parent_rc(),
            items,
            tracker: None,
        }
    }

    fn tracked(parent: &'p Input<'a, 's>, items: I, key: SlotKey, start: usize) -> Self {
        Self {
            parent,
            parent_rc: parent.path.as_parent_rc(),
            items,
            tracker: Some(SeqTracker {
                key,
                initial_count: start,
                count: start,
                errors: Vec::new(),
                failed_paths: Vec::new(),
            }),
        }
    }
}

impl<I> Drop for Items<'_, '_, '_, I> {
    fn drop(&mut self) {
        if let Some(tracker) = self.tracker.take() {
            self.parent.state.commit_settled(
                tracker.key,
                tracker.initial_count,
                tracker.count,
                tracker.errors,
                tracker.failed_paths,
            );
        }
    }
}

impl<'a, I: Iterator<Item = (SegmentName<'a>, &'a InputValue)>> de::SeqAccess<'a> for Items<'_, 'a, '_, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        loop {
            let Some((index, item)) = self.items.next() else {
                return Ok(None);
            };
            let (err_start, fp_start) = if self.tracker.is_some() {
                (
                    self.parent.state.errors.borrow().len(),
                    self.parent.state.failed_paths.borrow().len(),
                )
            } else {
                (0, 0)
            };

            let child = self
                .parent
                .child_with_parent(self.parent_rc.clone(), index, Slot::Value(item));
            let child = match self.parent.state.failed_path(&child.path) {
                Some(failed) => {
                    self.parent
                        .state
                        .record(&child.path.to_vec(), &failed.message, failed.kind);
                    if failed.skip {
                        if let Some(tracker) = self.tracker.as_mut() {
                            tracker.record_element(self.parent.state, err_start, fp_start);
                        }
                        continue;
                    }
                    Input {
                        slot: Slot::Placeholder(failed.attempt),
                        ..child
                    }
                }
                None => child,
            };
            let path = child.path.clone();
            check_special_slot::<T>(child.slot).map_err(|failure| failure.at_path(&path))?;
            let value = seed.deserialize(child).map_err(|failure| failure.at_path(&path))?;
            if let Some(tracker) = self.tracker.as_mut() {
                tracker.record_element(self.parent.state, err_start, fp_start);
            }
            return Ok(Some(value));
        }
    }
}

struct Placeholders<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    parent_rc: Option<Rc<Segment<'a>>>,
    index: usize,
    len: usize,
}

impl<'p, 'a, 's> Placeholders<'p, 'a, 's> {
    fn new(parent: &'p Input<'a, 's>, len: usize) -> Self {
        Self {
            parent,
            parent_rc: parent.path.as_parent_rc(),
            index: 0,
            len,
        }
    }
}

impl<'a> de::SeqAccess<'a> for Placeholders<'_, 'a, '_> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        if self.index == self.len {
            return Ok(None);
        }
        let current = self.index;
        self.index += 1;
        let child = self.parent.child_with_parent(
            self.parent_rc.clone(),
            SegmentName::Index(current),
            Slot::Placeholder(0),
        );
        let path = child.path.clone();
        seed.deserialize(child)
            .map(Some)
            .map_err(|failure| failure.at_path(&path))
    }
}

/// A map's entries, found one at a time as the visitor asks for them, so a reading that fails
/// early doesn't walk the rest of a large map. Declared fields come first, then the map's others.
struct Fields<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    parent_rc: Option<Rc<Segment<'a>>>,
    fields: &'static [&'static str],
    declared: std::slice::Iter<'static, &'static str>,
    source: Source<'a>,
    value: Option<(&'a str, Slot<'a>)>,
    last_key: &'p Cell<Option<&'a str>>,
}

/// What a [`Fields`] reads: a map, with its entries still to read, or a placeholder, which offers
/// only the declared fields.
enum Source<'a> {
    Map(&'a InputObject, indexmap::map::Iter<'a, String, InputValue>),
    Placeholder,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(
        parent: &'p Input<'a, 's>,
        map: &'a InputObject,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            parent_rc: parent.path.as_parent_rc(),
            fields,
            declared: fields.iter(),
            source: Source::Map(map, map.iter()),
            value: None,
            last_key,
        }
    }

    fn placeholder(
        parent: &'p Input<'a, 's>,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            parent_rc: parent.path.as_parent_rc(),
            fields,
            declared: fields.iter(),
            source: Source::Placeholder,
            value: None,
            last_key,
        }
    }

    /// The next entry, with `None` for a value left out of this reading.
    fn next_entry(&mut self) -> Option<(&'a str, Option<Slot<'a>>)> {
        loop {
            let (key, slot) = match (self.declared.next(), &mut self.source) {
                (Some(&field), Source::Map(map, _)) => (field, map.get(field).map(Slot::Value)),
                (Some(&field), Source::Placeholder) => (field, Some(Slot::Placeholder(0))),
                (None, Source::Map(_, others)) => {
                    let fields = self.fields;
                    let (key, value) = others.find(|(key, _)| !fields.contains(&key.as_str()))?;
                    (key.as_str(), Some(Slot::Value(value)))
                }
                (None, Source::Placeholder) => return None,
            };

            match (self.parent.state.failed_field(self.parent, key), slot) {
                (Some(failed), _) if failed.skip => return Some((key, None)),
                (Some(failed), _) => return Some((key, Some(Slot::Placeholder(failed.attempt)))),
                (None, Some(slot)) => return Some((key, Some(slot))),
                (None, None) => {}
            }
        }
    }
}

fn path_of(parent: &Input<'_, '_>, field: &str) -> Vec<String> {
    let mut path = parent.path.to_vec();
    path.push(field.to_owned());
    path
}

impl<'a> de::MapAccess<'a> for Fields<'_, 'a, '_> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        let (key, slot) = loop {
            match self.next_entry() {
                None => return Ok(None),
                Some((key, Some(slot))) => break (key, slot),
                Some((key, None)) => {
                    let path = path_of(self.parent, key);
                    if let Some(failed) = self.parent.state.failed(&path)
                        && !matches!(self.parent.slot, Slot::Placeholder(_))
                    {
                        self.parent.state.record(&path, &failed.message, failed.kind);
                    }
                }
            }
        };
        self.last_key.set(Some(key));
        self.value = Some((key, slot));

        check_special_key::<K>(key).map_err(|failure| failure.at(&path_of(self.parent, key)))?;

        seed.deserialize(Key(key))
            .map(Some)
            .map_err(|failure| match failure.kind {
                Kind::Unknown(_) => failure.at_path(&self.parent.path),
                _ => failure.at(&path_of(self.parent, key)),
            })
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let (key, slot) = self.value.take().expect("a key before its value");
        let child = self
            .parent
            .child_with_parent(self.parent_rc.clone(), SegmentName::Key(key), slot);

        // Serde reported this field missing on an earlier reading, and a left-out `Sometimes` field is `Missing`...
        if matches!(self.source, Source::Map(map, _) if !map.contains_key(key)) && is_sometimes::<V::Value>() {
            return seed
                .deserialize(LeftOut)
                .map_err(|failure| failure.at_path(&child.path));
        }

        if let Some(failed) = self.parent.state.failed_path(&child.path)
            && !matches!(self.parent.slot, Slot::Placeholder(_))
        {
            self.parent
                .state
                .record(&child.path.to_vec(), &failed.message, failed.kind);
        }
        let path = child.path.clone();
        check_special_slot::<V>(child.slot).map_err(|failure| failure.at_path(&path))?;
        seed.deserialize(child).map_err(|failure| failure.at_path(&path))
    }
}

fn is_sometimes<T>() -> bool {
    let sometimes = std::any::type_name::<Sometimes<()>>();
    let generic = sometimes.strip_suffix("()>").expect("a generic type name");
    std::any::type_name::<T>().starts_with(generic)
}

/// The input of a [`Sometimes`] field that the input leaves out, which decodes as `Missing`.
struct LeftOut;

impl<'a> de::Deserializer<'a> for LeftOut {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
        unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

struct Key<'a>(&'a str);

/// Whether `key` is a canonical base-10 integer spelling (no leading `+`, no `-0`, no leading zeros).
fn is_canonical_integer_key(key: &str, signed: bool) -> bool {
    let digits = match key.as_bytes() {
        [b'-', rest @ ..] if signed => {
            if !matches!(rest, [b'1'..=b'9', ..]) {
                return false;
            }
            rest
        }
        bytes => bytes,
    };
    match digits {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

macro_rules! key_integer {
    ($($method:ident => $kind:ty, $visit:ident, $signed:expr;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                if !is_canonical_integer_key(self.0, $signed) {
                    return Err(Failure::new(Kind::Invalid));
                }
                match self.0.parse::<$kind>() {
                    Ok(value) => visitor.$visit(value),
                    Err(_) => Err(Failure::new(Kind::Invalid)),
                }
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Key<'a> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(self.0).is_err() {
            return Err(Failure::new(Kind::Invalid));
        }
        visitor.visit_borrowed_str(self.0)
    }

    key_integer! {
        deserialize_i8 => i8, visit_i8, true;
        deserialize_i16 => i16, visit_i16, true;
        deserialize_i32 => i32, visit_i32, true;
        deserialize_i64 => i64, visit_i64, true;
        deserialize_i128 => i128, visit_i128, true;
        deserialize_u8 => u8, visit_u8, false;
        deserialize_u16 => u16, visit_u16, false;
        deserialize_u32 => u32, visit_u32, false;
        deserialize_u64 => u64, visit_u64, false;
        deserialize_u128 => u128, visit_u128, false;
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool f32 f64 char str string bytes byte_buf option unit unit_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct RawValueEntry(Option<Rc<str>>);

impl<'a> de::MapAccess<'a> for RawValueEntry {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        if self.0.is_some() {
            seed.deserialize(de::value::StrDeserializer::<Failure>::new(
                "$serde_json::private::RawValue",
            ))
            .map(Some)
        } else {
            Ok(None)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let raw = self.0.take().expect("next_value_seed called after next_key_seed");
        seed.deserialize(de::value::StrDeserializer::<Failure>::new(&raw))
    }
}

struct Variant<'a>(&'a str);

impl<'a> de::EnumAccess<'a> for Variant<'a> {
    type Error = Failure;
    type Variant = UnitVariant;

    fn variant_seed<V: DeserializeSeed<'a>>(self, seed: V) -> Result<(V::Value, UnitVariant), Failure> {
        let variant = seed.deserialize(de::value::StrDeserializer::<Failure>::new(self.0))?;
        Ok((variant, UnitVariant))
    }
}

struct UnitVariant;

impl<'a> de::VariantAccess<'a> for UnitVariant {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, _: T) -> Result<T::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn tuple_variant<V: Visitor<'a>>(self, _: usize, _: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn struct_variant<V: Visitor<'a>>(self, _: &'static [&'static str], _: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }
}

#[derive(Debug)]
pub struct Failure {
    path: Option<Vec<String>>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Missing(&'static str),
    Required,
    Unknown(String),
    Selected,
    Duplicate,
    Invalid,
}

impl Failure {
    const fn new(kind: Kind) -> Self {
        Self { path: None, kind }
    }

    fn at(mut self, path: &[String]) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    fn at_path(mut self, path: &Path<'_>) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    fn resolve(self) -> (Vec<String>, Message, DecodeFailure) {
        let mut path = self.path.unwrap_or_default();

        let (message, kind) = match self.kind {
            Kind::Missing(field) => {
                path.push(field.to_owned());
                (Message::rule("required"), DecodeFailure::MissingOrNull)
            }
            Kind::Required => (Message::rule("required"), DecodeFailure::MissingOrNull),
            Kind::Unknown(field) => {
                path.push(field);
                (Message::rule("prohibited"), DecodeFailure::TypeMismatch)
            }
            Kind::Selected => (Message::rule("selected").implied_by_type(), DecodeFailure::TypeMismatch),
            Kind::Duplicate | Kind::Invalid => (Message::rule("invalid"), DecodeFailure::TypeMismatch),
        };

        (path, message, kind)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Missing(field) => write!(f, "missing field `{field}`"),
            Kind::Required => f.write_str("required value"),
            Kind::Unknown(field) => write!(f, "unknown field `{field}`"),
            Kind::Selected => f.write_str("unknown variant"),
            Kind::Duplicate | Kind::Invalid => f.write_str("invalid value"),
        }
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    // Hide type-provided messages that may expose submitted values or developer-only details...
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::new(Kind::Invalid)
    }

    fn invalid_type(_: de::Unexpected<'_>, _: &dyn de::Expected) -> Self {
        Self::new(Kind::Invalid)
    }

    fn missing_field(field: &'static str) -> Self {
        Self::new(Kind::Missing(field))
    }

    fn duplicate_field(_field: &'static str) -> Self {
        Self::new(Kind::Duplicate)
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::new(Kind::Unknown(field.to_owned()))
    }

    fn unknown_variant(_: &str, _: &'static [&'static str]) -> Self {
        Self::new(Kind::Selected)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::*;

    fn read<T: DeserializeOwned>(input: &Value) -> Result<T, InvalidInput> {
        let input = crate::http::input::from_json_map(input.as_object().unwrap().clone());
        deserialize_input(&input)
    }

    fn errors(invalid: &InvalidInput) -> Vec<(&str, &str)> {
        invalid
            .errors()
            .iter()
            .flat_map(|(field, messages)| messages.iter().map(move |message| (field.as_str(), message.as_str())))
            .collect()
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct NewUser {
        name: String,
        age: u8,
    }

    #[test]
    fn values_out_of_the_types_range_say_so() {
        let invalid = read::<NewUser>(&json!({ "name": "Taylor", "age": "300" })).unwrap_err();

        assert_eq!(errors(&invalid), [("age", "The age field must be between 0 and 255.")]);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        Active,
        Archived,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Filter {
        status: Status,
        page: u32,
    }

    #[test]
    fn variants_and_unknown_fields_have_laravels_messages() {
        let invalid = read::<Filter>(&json!({ "status": "deleted", "page": "2", "admin": "1" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("status", "The selected status is invalid."),
                ("admin", "The admin field is prohibited."),
            ]
        );
    }

    #[test]
    fn settled_list_items_are_not_reread_after_later_failures() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Line {
            sku: String,
            quantity: u32,
        }

        #[derive(Debug, Deserialize)]
        struct Order {
            lines: Vec<Line>,
        }

        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<InputValue> = lines.chain((0..10).map(|_| json!({}))).map(InputValue::from).collect();

        let mut input = InputObject::new();
        input.insert("lines".to_owned(), InputValue::array(lines));

        let invalid = deserialize_input::<Order>(&input).unwrap_err();
        let found = errors(&invalid);
        assert_eq!(found.len(), 20);
        assert_eq!(found[0], ("lines.10000.sku", "The lines.10000.sku field is required."));
        assert_eq!(
            found[19],
            ("lines.10009.quantity", "The lines.10009.quantity field is required.")
        );

        let outcome = decode_for_validation::<Order>(&input);
        assert_eq!(outcome.errors.len(), 20);
        assert_eq!(outcome.value.expect("recovered order").lines.len(), 10_010);
    }

    #[test]
    fn reading_large_input_again_is_bounded() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct LargePrefixOrder {
            metadata: HashMap<String, u32>,
            items: Vec<OrderLine>,
        }

        let metadata: InputObject = (0..50_000)
            .map(|index| (format!("k{index}"), InputValue::from(json!(index))))
            .collect();
        let mut input = InputObject::new();
        input.insert("metadata".to_owned(), InputValue::object(metadata));
        input.insert(
            "items".to_owned(),
            InputValue::array(vec![InputValue::from(json!({})); 20]),
        );

        let invalid = deserialize_input::<LargePrefixOrder>(&input).unwrap_err();
        let found = errors(&invalid);
        assert_eq!(found[0], ("items.0.name", "The items.0.name field is required."));
        assert!(found.len() < 20, "only some missing fields are read again: {found:?}");
    }

    #[test]
    fn settled_items_preserve_inline_mismatches_and_passwords_across_retries() {
        #[derive(Debug, Deserialize)]
        struct Entry {
            name: String,
            qty: u32,
            #[expect(dead_code, reason = "only password path collection is under test")]
            secret: crate::hash::Password,
        }

        #[derive(Debug, Deserialize)]
        struct Batch {
            entries: Vec<Entry>,
        }

        let payload = json!({
            "entries": [
                { "name": "first", "qty": "bad", "secret": "p0" },
                { "qty": "also-bad", "secret": "p1" },
                { "name": "third", "qty": 7, "secret": "p2" },
                { "secret": "p3" }
            ]
        });
        let input = crate::http::input::from_json_map(payload.as_object().unwrap().clone());

        let (result, passwords) = deserialize_input_passwords::<Batch>(&input);
        let invalid = result.unwrap_err();
        assert_eq!(
            errors(&invalid),
            [
                ("entries.0.qty", "The entries.0.qty field must be an integer."),
                ("entries.1.name", "The entries.1.name field is required."),
                ("entries.1.qty", "The entries.1.qty field must be an integer."),
                ("entries.3.name", "The entries.3.name field is required."),
                ("entries.3.qty", "The entries.3.qty field is required."),
            ]
        );
        assert_eq!(
            passwords,
            vec![
                vec!["entries", "0", "secret"],
                vec!["entries", "1", "secret"],
                vec!["entries", "2", "secret"],
                vec!["entries", "3", "secret"],
            ]
        );

        let outcome = decode_for_validation::<Batch>(&input);
        assert_eq!(
            outcome.errors.iter().map(DecodeError::key).collect::<Vec<_>>(),
            [
                "entries.0.qty",
                "entries.1.name",
                "entries.1.qty",
                "entries.3.name",
                "entries.3.qty"
            ]
        );
        assert_eq!(outcome.passwords, passwords);
        let recovered = outcome.value.expect("recovered batch");
        assert_eq!(recovered.entries.len(), 4);
        assert_eq!(recovered.entries[0].name, "first");
        assert_eq!(recovered.entries[2].name, "third");
        assert_eq!(recovered.entries[2].qty, 7);
    }

    #[test]
    fn custom_length_checking_sequence_falls_back_to_full_reading() {
        #[derive(Debug)]
        struct AtLeastTwo<T>(Vec<T>);

        impl<'de, T: Deserialize<'de>> Deserialize<'de> for AtLeastTwo<T> {
            fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let items = Vec::<T>::deserialize(deserializer)?;
                if items.len() < 2 {
                    return Err(de::Error::custom("expected at least two items"));
                }
                Ok(Self(items))
            }
        }

        #[derive(Debug, Deserialize)]
        struct Envelope {
            items: AtLeastTwo<OrderLine>,
        }

        let payload = json!({ "items": [{ "name": "ok" }, {}] });
        let input = crate::http::input::from_json_map(payload.as_object().unwrap().clone());

        let invalid = deserialize_input::<Envelope>(&input).unwrap_err();
        assert_eq!(
            errors(&invalid),
            [("items.1.name", "The items.1.name field is required.")]
        );

        let outcome = decode_for_validation::<Envelope>(&input);
        assert_eq!(
            outcome.errors.iter().map(DecodeError::key).collect::<Vec<_>>(),
            ["items.1.name"]
        );
        assert_eq!(outcome.value.expect("recovered envelope").items.0.len(), 2);
    }

    #[test]
    fn deserialize_value_stops_after_one_reading() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: AtomicUsize = AtomicUsize::new(0);

        #[derive(Debug)]
        struct CountingPair;

        impl<'de> Deserialize<'de> for CountingPair {
            fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                #[derive(Deserialize)]
                struct Inner {
                    _first: String,
                    _second: String,
                }
                CALLS.fetch_add(1, Ordering::Relaxed);
                let _ = Inner::deserialize(deserializer)?;
                Ok(Self)
            }
        }

        CALLS.store(0, Ordering::Relaxed);
        let value = InputValue::from(json!({}));
        let err = value.deserialize::<CountingPair>().unwrap_err();
        assert_eq!(err.default_message("first"), "The first field is required.");
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn large_raw_value_before_failing_list_is_cached_and_bounded() {
        #[derive(Debug, Deserialize)]
        struct WithRaw {
            payload: Box<serde_json::value::RawValue>,
            items: Vec<OrderLine>,
        }

        let mut input = InputObject::new();
        input.insert("payload".to_owned(), InputValue::from("x".repeat(500_000)));
        input.insert(
            "items".to_owned(),
            InputValue::array(vec![InputValue::from(json!({})); MAX_READINGS]),
        );

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<WithRaw>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let count = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("large RawValue is cached and bounded across retries");
        assert!(count < MAX_READINGS, "RawValue weight bounds retries: {count}");

        // A small `RawValue` beside a missing field still recovers the complete payload...
        let small = json!({ "payload": { "a": 1 }, "items": [{}] });
        let small = crate::http::input::from_json_map(small.as_object().unwrap().clone());
        let outcome = decode_for_validation::<WithRaw>(&small);
        assert_eq!(
            outcome.errors.iter().map(DecodeError::key).collect::<Vec<_>>(),
            ["items.0.name"]
        );
        let recovered = outcome.value.expect("recovered WithRaw");
        assert_eq!(recovered.payload.get(), r#"{"a":1}"#);
        assert_eq!(recovered.items.len(), 1);
    }

    #[test]
    fn deeply_nested_input_with_an_earlier_failure_stays_fast() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only decoding is under test")]
        struct Deep {
            missing: String,
            settings: Value,
        }

        let mut leaf = InputValue::array(vec![InputValue::from(json!(1)); 5_000]);
        for _ in 0..100 {
            let mut wrapper = InputObject::new();
            wrapper.insert("nested".to_owned(), leaf);
            leaf = InputValue::object(wrapper);
        }
        let mut input = InputObject::new();
        input.insert("settings".to_owned(), leaf);

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = decode_for_validation::<Deep>(&input);
            let _ = done.send((outcome.errors.len(), outcome.value.is_some()));
        });

        let (error_count, has_value) = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("retry reading hashes deep paths in O(1) per value");
        assert_eq!(error_count, 1);
        assert!(has_value);
    }

    #[test]
    fn a_value_that_fails_its_type_doesnt_hide_later_missing_fields() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Event {
            starts_on: crate::time::civil::Date,
            address: std::net::IpAddr,
            seats: NonZeroU32,
            title: String,
            remember: bool,
        }

        let invalid =
            read::<Event>(&json!({ "starts_on": "2024-13-01", "address": "nowhere", "seats": "0" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("starts_on", "The starts on field is invalid."),
                ("address", "The address field is invalid."),
                ("seats", "The seats field is invalid."),
                ("title", "The title field is required."),
                ("remember", "The remember field is required."),
            ]
        );
    }

    #[test]
    fn a_type_that_needs_a_placeholder_text_finds_it_once() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Ticket {
            event_id: uuid::Uuid,
        }

        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Tickets {
            tickets: Vec<Ticket>,
        }

        let invalid = read::<Tickets>(&json!({ "tickets": vec![json!({}); 250] })).unwrap_err();

        let errors = errors(&invalid);
        assert_eq!(errors.len(), 250);
        assert_eq!(
            errors.last(),
            Some(&("tickets.249.event_id", "The tickets.249.event_id field is required."))
        );
    }

    #[derive(Debug, Deserialize)]
    struct OrderLine {
        #[expect(dead_code, reason = "only decoding is under test")]
        name: String,
    }

    #[derive(Debug, Deserialize)]
    struct BigOrder {
        #[expect(dead_code, reason = "only decoding is under test")]
        items: Vec<OrderLine>,
    }

    #[test]
    fn input_the_type_never_reaches_doesnt_cost_a_reading_each() {
        let mut input = InputObject::new();
        input.insert(
            "items".to_owned(),
            InputValue::array(vec![InputValue::from(json!({})); MAX_READINGS]),
        );
        input.extend((0..100_000).map(|key| (key.to_string(), InputValue::from(json!(0)))));

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<BigOrder>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let errors = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("each reading reads only the input it reaches");
        assert_eq!(errors, MAX_READINGS);
    }

    #[test]
    fn a_list_sent_as_an_object_is_put_in_order_once() {
        let count = 100_000;
        let items: InputObject = (0..count)
            .map(|at| ((at * 7919 % count).to_string(), InputValue::from(json!({}))))
            .collect();
        let mut input = InputObject::new();
        input.insert("items".to_owned(), InputValue::object(items));

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<BigOrder>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let errors = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("each reading reads only the items it reaches");
        assert_eq!(errors, MAX_READINGS + 1);
    }

    #[test]
    fn decimal_target_detects_wrapped_decimals() {
        use crate::numeric::Decimal;

        assert!(is_decimal_target::<Decimal>());
        assert!(is_decimal_target::<Option<Box<Decimal>>>());
        assert!(is_decimal_target::<Sometimes<Decimal>>());
        assert!(!is_decimal_target::<String>());
        assert!(!is_decimal_target::<Vec<Decimal>>());
    }

    #[test]
    fn decimal_index_set_and_index_map_reject_extreme_exponents_without_aborting() {
        use indexmap::{IndexMap, IndexSet};

        use crate::numeric::Decimal;

        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only decoding is under test")]
        struct IndexedDecimals {
            set: IndexSet<Decimal>,
            map: IndexMap<Decimal, String>,
        }

        let raw: &serde_json::value::RawValue = serde_json::from_str(
            r#"{"set":["1e9223372036854775807",1e9223372036854775807],"map":{"1e9223372036854775807":"x"}}"#,
        )
        .unwrap();
        let (payload, _) = crate::http::input::from_raw_json(raw, None).unwrap();
        let invalid = deserialize::<IndexedDecimals>(&payload).unwrap_err();
        let fields: Vec<&str> = invalid.errors().keys().map(String::as_str).collect();
        assert_eq!(fields, ["set.0", "set.1", "map.1e9223372036854775807"]);
    }

    #[test]
    fn wrapped_targets_are_found_through_every_wrapper_on_every_call() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        let ulid = std::any::type_name::<crate::str::Ulid>();
        for _ in 0..2 {
            assert!(is_wrapped_target::<crate::str::Ulid>(ulid));
            assert!(is_wrapped_target::<PhantomData<crate::str::Ulid>>(ulid));
            assert!(is_wrapped_target::<PhantomData<Option<Box<crate::str::Ulid>>>>(ulid));
            assert!(is_wrapped_target::<Arc<Rc<Cell<crate::str::Ulid>>>>(ulid));
            assert!(is_wrapped_target::<Mutex<RwLock<RefCell<crate::str::Ulid>>>>(ulid));
            assert!(is_wrapped_target::<Cow<'static, crate::str::Ulid>>(ulid));
            assert!(is_wrapped_target::<Sometimes<crate::str::Ulid>>(ulid));
            assert!(is_wrapped_target::<Wrapping<Saturating<crate::str::Ulid>>>(ulid));
            assert!(!is_wrapped_target::<i64>(ulid));
            assert!(!is_wrapped_target::<PhantomData<i64>>(ulid));
            assert!(!is_wrapped_target::<PhantomData<String>>(ulid));
            assert!(!is_wrapped_target::<Vec<crate::str::Ulid>>(ulid));
            assert!(!is_wrapped_target::<Option<Vec<crate::str::Ulid>>>(ulid));
            assert!(!is_wrapped_target::<crate::str::Ulid>(std::any::type_name::<String>()));
        }
    }
}
