use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use futures_util::{FutureExt, future::BoxFuture};

use serde_json::Value;

use super::messages::Message;
use super::{Field, InputValue, Number, RuleError, ValidationRule};

/// A built-in or custom input validation rule.
///
/// Build rules with the constructors, such as [`Rule::required`] and [`Rule::max_length`].
///
/// Each `#[validate(..)]` attribute has a constructor of the same name. Where an attribute takes a
/// list of values, the constructor takes an array. These constructors differ from their
/// attributes:
///
/// - `decimal(2, 4)` is [`Rule::decimal_between`].
/// - `distinct(email)` is `Rule::distinct_by("email")`.
/// - A bare `url` is `Rule::url(["http", "https"])`, and a bare `uuid` is `Rule::uuid(None)`.
/// - [`Rule::regex`], [`Rule::not_regex`], and [`Rule::date_format`] return a `Result`, because a
///   pattern can be invalid. The attributes check their patterns at compile time.
/// - With a table name, `exists("categories", "id")` is `Rule::exists_in::<i64>("categories", "id")`,
///   which names the field's type, and `unique("posts", "slug")` is
///   `Rule::unique_in::<String>("posts", "slug")`.
///
/// ```
/// use laravel::validation::{Rule, Rules};
///
/// let rules = Rules::new()
///     .field("username", [Rule::required(), Rule::ascii(), Rule::alpha_dash(), Rule::min_length(3)])
///     .field("terms", [Rule::accepted()])
///     .nullable("address")
///     .field("address", [Rule::required_unless("delivery", "pickup")])
///     .field("delivery", [Rule::one_of(["ship", "pickup"])]);
/// ```
#[derive(Clone, Debug)]
pub struct Rule {
    kind: Kind,
    message: Option<String>,
}

/// A string or enum variant accepted by [`Rule::one_of`] and [`Rule::not_one_of`].
///
/// ```
/// use laravel::validation::Rule;
///
/// #[derive(serde::Serialize, serde::Deserialize, laravel::Enum)]
/// #[serde(rename_all = "snake_case")]
/// enum Status { Draft, Published, Archived }
///
/// let rule = Rule::one_of([Status::Draft, Status::Published]);
/// ```
pub trait IntoRuleChoice {
    /// Returns the text to compare with the submitted value.
    fn into_rule_choice(self) -> String;
}

impl IntoRuleChoice for String {
    fn into_rule_choice(self) -> String {
        self
    }
}

impl IntoRuleChoice for &str {
    fn into_rule_choice(self) -> String {
        self.to_owned()
    }
}

impl IntoRuleChoice for Cow<'_, str> {
    fn into_rule_choice(self) -> String {
        self.into_owned()
    }
}

impl<T: Clone + IntoRuleChoice> IntoRuleChoice for &T {
    fn into_rule_choice(self) -> String {
        self.clone().into_rule_choice()
    }
}

/// A value that conditional and membership rules compare with, such as the `"ship"` in
/// `Rule::required_if("delivery", "ship")`. Booleans, numbers, strings, JSON values, lists, and
/// `Option`s convert into it.
#[derive(Clone, Debug)]
pub struct RuleValue(RuleCondition);

#[derive(Clone, Debug)]
pub(super) enum RuleCondition {
    Value(InputValue),
    Any(Vec<InputValue>),
}

impl RuleCondition {
    pub(super) fn matches(&self, actual: &super::decoded::Decoded<'_>) -> bool {
        match self {
            Self::Value(value) => actual.matches_condition(value),
            Self::Any(values) => values.iter().any(|value| actual.matches_condition(value)),
        }
    }

    pub(super) fn display(&self) -> String {
        use super::messages::display_value;

        match self {
            Self::Value(value) => display_value(value),
            Self::Any(values) => values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        }
    }
}

impl RuleValue {
    fn list(values: impl IntoIterator<Item = impl Into<Self>>) -> Self {
        Self(RuleCondition::Any(values.into_iter().map(Self::into_input).collect()))
    }

    fn into_input(value: impl Into<Self>) -> InputValue {
        match value.into().0 {
            RuleCondition::Value(value) => value,
            RuleCondition::Any(values) => InputValue::array(values),
        }
    }
}

macro_rules! rule_values {
    ($($type:ty),+ $(,)?) => { $(
        impl From<$type> for RuleValue {
            fn from(value: $type) -> Self {
                Self::from(InputValue::from(Value::from(value)))
            }
        }
    )+ };
}

rule_values!(
    (), bool, i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64,
    String, Value, serde_json::Number, serde_json::Map<String, Value>,
);

impl From<i128> for RuleValue {
    fn from(value: i128) -> Self {
        Self::from(InputValue::number(crate::http::input::InputNumber::from(value)))
    }
}

impl From<u128> for RuleValue {
    fn from(value: u128) -> Self {
        Self::from(InputValue::number(crate::http::input::InputNumber::from(value)))
    }
}

impl From<InputValue> for RuleValue {
    fn from(value: InputValue) -> Self {
        Self(RuleCondition::Value(value))
    }
}

impl<T: Clone + Into<RuleValue>> From<&T> for RuleValue {
    fn from(value: &T) -> Self {
        value.clone().into()
    }
}

impl From<&str> for RuleValue {
    fn from(value: &str) -> Self {
        Self::from(InputValue::from(value))
    }
}

impl From<Cow<'_, str>> for RuleValue {
    fn from(value: Cow<'_, str>) -> Self {
        Self::from(InputValue::from_owned_string(value.into_owned()))
    }
}

impl<T: Into<RuleValue>> From<Vec<T>> for RuleValue {
    fn from(values: Vec<T>) -> Self {
        Self::list(values)
    }
}

impl<T: Into<RuleValue>, const N: usize> From<[T; N]> for RuleValue {
    fn from(values: [T; N]) -> Self {
        Self::list(values)
    }
}

impl<T: Clone + Into<RuleValue>> From<&[T]> for RuleValue {
    fn from(values: &[T]) -> Self {
        Self::list(values)
    }
}

impl<T: Into<RuleValue>> From<Option<T>> for RuleValue {
    fn from(value: Option<T>) -> Self {
        value.map_or_else(|| Self::from(InputValue::null()), Into::into)
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Bail,
    Custom(CustomRule),

    Required,
    Filled,
    Present,
    Missing,
    Prohibited,
    Accepted,
    Declined,
    Prohibits(Vec<String>),
    RequiredIf(String, RuleCondition),
    AcceptedIf(String, RuleCondition),
    DeclinedIf(String, RuleCondition),
    PresentIf(String, RuleCondition),
    MissingIf(String, RuleCondition),
    ProhibitedIf(String, RuleCondition),
    RequiredUnless(String, RuleCondition),
    PresentUnless(String, RuleCondition),
    MissingUnless(String, RuleCondition),
    ProhibitedUnless(String, RuleCondition),
    RequiredIfAccepted(String),
    RequiredIfDeclined(String),
    ProhibitedIfAccepted(String),
    ProhibitedIfDeclined(String),
    RequiredWith(Vec<String>),
    RequiredWithAll(Vec<String>),
    RequiredWithout(Vec<String>),
    RequiredWithoutAll(Vec<String>),
    PresentWith(Vec<String>),
    PresentWithAll(Vec<String>),
    MissingWith(Vec<String>),
    MissingWithAll(Vec<String>),

    String,
    StringType,
    Password,
    /// A rule the field's type implies, such as `uuid` for a `Uuid` field, whose message the
    /// field's `invalid` message may word.
    FromType(Box<Kind>),
    MinLength(usize),
    MaxLength(usize),
    Ascii,
    Alpha,
    AlphaNum,
    AlphaDash,
    Lowercase,
    Uppercase,
    Email,
    UrlSchemes(Vec<String>),
    HexColor,
    Ip,
    Ipv4,
    Ipv6,
    MacAddress,
    Json,
    Uuid(Option<u8>),
    Ulid,
    Regex(regex::Regex),
    NotRegex(regex::Regex),
    Base64,
    Digits(usize),
    DigitsBetween(usize, usize),
    MinDigits(usize),
    MaxDigits(usize),
    OneOf(Vec<String>),
    NotOneOf(Vec<String>),
    StartsWith(Vec<String>),
    DoesntStartWith(Vec<String>),
    EndsWith(Vec<String>),
    DoesntEndWith(Vec<String>),
    Same(String),
    Different(String),
    Confirmed,
    CurrentPassword,
    /// `None` checks the application's [`PasswordRule`](super::PasswordRule).
    StrongPassword(Option<super::PasswordRule>),
    Database(Arc<dyn DatabaseRule>),

    MinValue(Number),
    MaxValue(Number),
    Between {
        min: Number,
        max: Number,
    },
    Gt(String),
    Gte(String),
    Lt(String),
    Lte(String),
    Decimal(usize),
    DecimalBetween(usize, usize),
    MultipleOf(Number),

    Date,
    DateTime,
    Timezone,
    /// [`Rule::date_format`] checks the formats before use. This variant doesn't.
    DateFormat(Vec<String>),
    DateEquals(String),
    After(String),
    AfterOrEqual(String),
    AfterToday,
    TodayOrAfter,
    BeforeToday,
    TodayOrBefore,
    Before(String),
    BeforeOrEqual(String),

    MinItems(usize),
    MaxItems(usize),
    List,
    AllowedKeys(Vec<String>),
    RequiredKeys(Vec<String>),
    Contains(Vec<InputValue>),
    DoesntContain(Vec<InputValue>),
    Distinct,
    DistinctBy(String),

    File,
    Image,
    Mimes(Vec<String>),
    Extensions(Vec<String>),
    MinKilobytes(usize),
    MaxKilobytes(usize),
}

impl Rule {
    const fn new(kind: Kind) -> Self {
        Self { kind, message: None }
    }

    /// The rule's name, as its `#[validate(...)]` attribute and constructor spell it:
    /// `required`, `required_without`, `max_length`. A rule the field's type implies has the
    /// implied rule's name, a custom rule is `custom` and a database rule `database`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        kind_name(&self.kind)
    }

    /// The rule's parameters, as its constructor took them: the other fields' names for
    /// `required_without(phone, email)`, the field and its values for `required_if`, the
    /// limit for `max_length(255)`. Rules without parameters, and custom and database rules,
    /// have none.
    ///
    /// ```
    /// use laravel::validation::Rule;
    /// use serde_json::json;
    ///
    /// let rule = Rule::required_if("delivery", "ship");
    ///
    /// assert_eq!(rule.name(), "required_if");
    /// assert_eq!(rule.parameters(), [json!("delivery"), json!(["ship"])]);
    /// ```
    #[must_use]
    pub fn parameters(&self) -> Vec<Value> {
        kind_parameters(&self.kind)
    }

    /// Replaces the message this rule reports when it fails.
    ///
    /// The message may use the rule's placeholders, such as `:attribute`, `:min`, `:max`, `:other`,
    /// `:value`, `:index`, and `:position`. For a custom rule, the replacement applies when the
    /// rule rejects input with [`Field::reject`].
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .field("email", [Rule::required().message("Please enter your :attribute.")])
    ///     .label("email", "email address");
    ///
    /// let input = serde_json::from_value(json!({}))?;
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["email"], ["Please enter your email address."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Stops validating this field and its children after the field's first failed rule. The rule
    /// takes effect wherever it appears in the field's rule list.
    #[must_use]
    pub const fn bail() -> Self {
        Self::new(Kind::Bail)
    }

    /// Requires a string without converting numbers or booleans to text.
    #[must_use]
    pub const fn string() -> Self {
        Self::new(Kind::String)
    }

    /// Requires at least this many Unicode scalar values in a string.
    #[must_use]
    pub const fn min_length(min: usize) -> Self {
        Self::new(Kind::MinLength(min))
    }

    /// Allows at most this many Unicode scalar values in a string.
    #[must_use]
    pub const fn max_length(max: usize) -> Self {
        Self::new(Kind::MaxLength(max))
    }

    /// Requires a scalar whose text representation is one of these choices.
    /// Pass strings or variants of an enum that derives `Enum`. Each variant uses its Serde name.
    pub fn one_of(values: impl IntoIterator<Item = impl IntoRuleChoice>) -> Self {
        Self::new(Kind::OneOf(
            values.into_iter().map(IntoRuleChoice::into_rule_choice).collect(),
        ))
    }

    /// Rejects scalars whose text representation is one of these choices.
    /// Choices compare as for [`Rule::one_of`].
    pub fn not_one_of(values: impl IntoIterator<Item = impl IntoRuleChoice>) -> Self {
        Self::new(Kind::NotOneOf(
            values.into_iter().map(IntoRuleChoice::into_rule_choice).collect(),
        ))
    }

    /// Requires the same value in `<name>_confirmation`, such as `password_confirmation` for
    /// `password`. The confirmation decodes as the field's type, and the values compare as for
    /// [`Rule::same`].
    #[must_use]
    pub const fn confirmed() -> Self {
        Self::new(Kind::Confirmed)
    }

    /// Requires the same value as another field. A missing field counts as null.
    ///
    /// Typed fields compare their decoded values, so `1` and `"1"` match on two `u32` fields.
    /// Untyped JSON values keep their types, so they differ on two `serde_json::Value` fields. A
    /// field of your own type needs `PartialEq`, `Eq`, and `Hash`; without them, validation fails
    /// with an error that names the type.
    pub fn same(field: impl Into<String>) -> Self {
        Self::new(Kind::Same(field.into()))
    }

    /// Requires a different value from another field, compared as for [`Rule::same`]. The rule
    /// passes when the other field is missing.
    pub fn different(field: impl Into<String>) -> Self {
        Self::new(Kind::Different(field.into()))
    }

    /// Requires a string containing only Unicode letters and combining marks.
    #[must_use]
    pub const fn alpha() -> Self {
        Self::new(Kind::Alpha)
    }

    /// Requires a string or number made of Unicode letters, marks, or numbers.
    #[must_use]
    pub const fn alpha_num() -> Self {
        Self::new(Kind::AlphaNum)
    }

    /// Requires a string or number made of Unicode letters, marks, numbers, dashes, or underscores.
    #[must_use]
    pub const fn alpha_dash() -> Self {
        Self::new(Kind::AlphaDash)
    }

    /// Requires a string containing only ASCII characters, including control characters.
    #[must_use]
    pub const fn ascii() -> Self {
        Self::new(Kind::Ascii)
    }

    /// Requires a string that Unicode lowercasing leaves unchanged.
    #[must_use]
    pub const fn lowercase() -> Self {
        Self::new(Kind::Lowercase)
    }

    /// Requires a string that Unicode uppercasing leaves unchanged.
    #[must_use]
    pub const fn uppercase() -> Self {
        Self::new(Kind::Uppercase)
    }

    /// Requires a string that starts with one of these prefixes.
    pub fn starts_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::StartsWith(values.into_iter().map(Into::into).collect()))
    }

    /// Requires a string that ends with one of these suffixes.
    pub fn ends_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::EndsWith(values.into_iter().map(Into::into).collect()))
    }

    /// Rejects a string that starts with one of these prefixes.
    pub fn doesnt_start_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::DoesntStartWith(values.into_iter().map(Into::into).collect()))
    }

    /// Rejects a string that ends with one of these suffixes.
    pub fn doesnt_end_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::DoesntEndWith(values.into_iter().map(Into::into).collect()))
    }

    /// Requires exactly this many ASCII digits.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("pin", [Rule::digits(4)]);
    /// ```
    #[must_use]
    pub const fn digits(count: usize) -> Self {
        Self::new(Kind::Digits(count))
    }

    /// Requires a number of ASCII digits from `min` through `max`. A reversed range fails
    /// validation.
    #[must_use]
    pub const fn digits_between(min: usize, max: usize) -> Self {
        Self::new(Kind::DigitsBetween(min, max))
    }

    /// Requires at least this many ASCII digits.
    #[must_use]
    pub const fn min_digits(min: usize) -> Self {
        Self::new(Kind::MinDigits(min))
    }

    /// Allows at most this many ASCII digits.
    #[must_use]
    pub const fn max_digits(max: usize) -> Self {
        Self::new(Kind::MaxDigits(max))
    }

    /// Requires a number greater than or equal to `min`. The value may be a JSON number or a
    /// numeric string. Any other value fails with the `numeric` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("quantity", [Rule::min_value(1)]);
    /// ```
    pub fn min_value(min: impl Into<Number>) -> Self {
        Self::new(Kind::MinValue(min.into()))
    }

    /// Requires a number less than or equal to `max`. The value may be a JSON number or a numeric
    /// string. Any other value fails with the `numeric` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("count", [Rule::max_value(u64::MAX)]);
    /// ```
    pub fn max_value(max: impl Into<Number>) -> Self {
        Self::new(Kind::MaxValue(max.into()))
    }

    /// Requires a number from `min` through `max`.
    ///
    /// The value may be a JSON number or a numeric string, as for [`Rule::min_value`]. A reversed
    /// interval or a NaN or infinite bound fails validation instead of panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("rating", [Rule::between(0.0, 5.0)]);
    /// ```
    pub fn between(min: impl Into<Number>, max: impl Into<Number>) -> Self {
        Self::new(Kind::Between {
            min: min.into(),
            max: max.into(),
        })
    }

    /// Requires a number greater than another submitted field.
    ///
    /// The other field's name resolves relative to the current object. The comparison fails when
    /// the other field is missing, null, or not numeric. A value that isn't numeric fails with the
    /// `numeric` message. Both values compare by their submitted decimal digits, without rounding.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("maximum", [Rule::gt("minimum")]);
    /// ```
    pub fn gt(field: impl Into<String>) -> Self {
        Self::new(Kind::Gt(field.into()))
    }

    /// Requires a number greater than or equal to another submitted field.
    ///
    /// The other field resolves and compares as for [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("maximum", [Rule::gte("minimum")]);
    /// ```
    pub fn gte(field: impl Into<String>) -> Self {
        Self::new(Kind::Gte(field.into()))
    }

    /// Requires a number less than another submitted field.
    ///
    /// The other field resolves and compares as for [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("discount", [Rule::lt("price")]);
    /// ```
    pub fn lt(field: impl Into<String>) -> Self {
        Self::new(Kind::Lt(field.into()))
    }

    /// Requires a number less than or equal to another submitted field.
    ///
    /// The other field resolves and compares as for [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("discount", [Rule::lte("price")]);
    /// ```
    pub fn lte(field: impl Into<String>) -> Self {
        Self::new(Kind::Lte(field.into()))
    }

    /// Requires exactly this many written decimal places in a numeric value.
    ///
    /// A numeric string keeps its trailing zeros, so `"1.50"` has two places. A leading sign is
    /// allowed, and scientific notation fails. A JSON number counts the places of its decoded
    /// value. The rule doesn't change the input.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Product {
    ///     #[validate(required, decimal(2))]
    ///     price: String,
    /// }
    ///
    /// let rules = Rules::new().field("price", [Rule::decimal(2)]);
    /// ```
    #[must_use]
    pub const fn decimal(places: usize) -> Self {
        Self::new(Kind::Decimal(places))
    }

    /// Requires a number of written decimal places from `min` through `max`. A reversed range fails
    /// validation.
    ///
    /// The rule counts places as [`Rule::decimal`] does.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("measurement", [Rule::decimal_between(2, 4)]);
    /// ```
    #[must_use]
    pub const fn decimal_between(min: usize, max: usize) -> Self {
        Self::new(Kind::DecimalBetween(min, max))
    }

    /// Requires an exact multiple of `divisor`. The rule compares decimal digits, so it doesn't
    /// suffer floating-point rounding: `"0.30"` is a multiple of `0.01`.
    ///
    /// A divisor may be negative. A zero, NaN, or infinite divisor fails validation instead of
    /// panicking. An input of zero is a multiple of every finite, nonzero divisor.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new().field("price", [Rule::multiple_of(0.01)]);
    /// let input = serde_json::from_value(json!({ "price": "0.30" }))?;
    ///
    /// assert!(rules.validate(&input).await.is_ok());
    /// # Ok(())
    /// # }
    /// ```
    pub fn multiple_of(divisor: impl Into<Number>) -> Self {
        Self::new(Kind::MultipleOf(divisor.into()))
    }

    /// Requires a real calendar date in `YYYY-MM-DD`, with a year from 0001 through 9999.
    ///
    /// The rule checks the submitted text, which serde can then decode into a
    /// [`civil::Date`](crate::time::civil::Date).
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Booking {
    ///     #[validate(required, date)]
    ///     starts_on: laravel::time::civil::Date,
    /// }
    ///
    /// let rules = Rules::new().field("starts_on", [Rule::required(), Rule::date()]);
    /// ```
    #[must_use]
    pub const fn date() -> Self {
        Self::new(Kind::Date)
    }

    /// Requires an RFC 3339 timestamp with seconds and an explicit UTC offset.
    ///
    /// The rule accepts four-digit years and up to nine digits of fractional seconds, within the
    /// range of a [`Timestamp`](crate::time::Timestamp). It rejects leap seconds. Serde can decode
    /// the text into a `Timestamp`.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Appointment {
    ///     #[validate(required, datetime)]
    ///     starts_at: laravel::time::Timestamp,
    /// }
    ///
    /// let rules = Rules::new().field("starts_at", [Rule::required(), Rule::datetime()]);
    /// ```
    #[must_use]
    pub const fn datetime() -> Self {
        Self::new(Kind::DateTime)
    }

    /// Requires submitted text that matches one of these `strftime` formats exactly, such as
    /// `%d/%m/%Y`.
    ///
    /// Each format must describe a complete calendar date, or a time of day that includes the
    /// hour. The rule checks that the date and time are real, then checks that formatting them
    /// again reproduces the submitted text. These formats don't change how serde decodes the field,
    /// so decode it as a `String` and parse it in the handler.
    ///
    /// # Errors
    ///
    /// Returns an error when the list is empty, or when a format has an invalid directive,
    /// describes an incomplete date, or can't be parsed, such as one with a timezone abbreviation
    /// (`%Z`).
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("birthday", [Rule::date_format(["%d/%m/%Y", "%Y-%m-%d"])?]);
    /// # Ok::<(), laravel::time::Error>(())
    /// ```
    pub fn date_format(formats: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, jiff::Error> {
        let formats: Vec<String> = formats.into_iter().map(Into::into).collect();
        if formats.is_empty() {
            return Err(jiff::Error::from_args(format_args!(
                "expected at least one date format"
            )));
        }
        for format in &formats {
            let sample = jiff::fmt::strtime::format(format, jiff::Timestamp::UNIX_EPOCH)?;
            super::dates::formatted(format, &sample)?;
        }
        Ok(Self::new(Kind::DateFormat(formats)))
    }

    /// Requires an IANA timezone name, such as `America/Chicago`. The rule looks the name up in the
    /// system's timezone database, or in a bundled copy when the system has none. It accepts
    /// aliases and `UTC`, and rejects numeric offsets and POSIX timezone expressions.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("timezone", [Rule::required(), Rule::timezone()]);
    /// ```
    #[must_use]
    pub const fn timezone() -> Self {
        Self::new(Kind::Timezone)
    }

    /// Requires a date or timestamp after another submitted field of the same kind.
    ///
    /// Both values must be calendar dates that [`Rule::date`] accepts, or timestamps that
    /// [`Rule::datetime`] accepts. Timestamps compare as instants, to the nanosecond. Comparing a
    /// calendar date with a timestamp fails. A value that's neither fails with the `date` message.
    ///
    /// A field with [`Rule::date_format`] is read in its own formats instead, which may also
    /// describe a time of day, or a date and time without an offset. When only this field has
    /// formats, the other field may use them too.
    ///
    /// The argument always names a field, never a literal date, and resolves relative to the
    /// current object. The comparison fails when the other field is missing, null, or malformed.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("ends_on", [Rule::after("starts_on")]);
    /// ```
    pub fn after(field: impl Into<String>) -> Self {
        Self::new(Kind::After(field.into()))
    }

    /// Requires a date or timestamp on or after another submitted field of the same kind.
    ///
    /// The values parse and the other field resolves as for [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("ends_on", [Rule::after_or_equal("starts_on")]);
    /// ```
    pub fn after_or_equal(field: impl Into<String>) -> Self {
        Self::new(Kind::AfterOrEqual(field.into()))
    }

    /// Requires a date after today. Today is the current date in UTC, as
    /// [`laravel::time::today`](crate::time::today) returns it. A timestamp that
    /// [`Rule::datetime`] accepts compares by its date in UTC, and a field with
    /// [`Rule::date_format`] is read in its own formats. A value without a date fails with the
    /// `date` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::after_today()]);
    /// ```
    #[must_use]
    pub const fn after_today() -> Self {
        Self::new(Kind::AfterToday)
    }

    /// Requires today's date or a later one, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::today_or_after()]);
    /// ```
    #[must_use]
    pub const fn today_or_after() -> Self {
        Self::new(Kind::TodayOrAfter)
    }

    /// Requires a date before today, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("born_on", [Rule::before_today()]);
    /// ```
    #[must_use]
    pub const fn before_today() -> Self {
        Self::new(Kind::BeforeToday)
    }

    /// Requires today's date or an earlier one, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("paid_on", [Rule::today_or_before()]);
    /// ```
    #[must_use]
    pub const fn today_or_before() -> Self {
        Self::new(Kind::TodayOrBefore)
    }

    /// Requires a date or timestamp before another submitted field of the same kind.
    ///
    /// The values parse and the other field resolves as for [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::before("ends_on")]);
    /// ```
    pub fn before(field: impl Into<String>) -> Self {
        Self::new(Kind::Before(field.into()))
    }

    /// Requires a date or timestamp on or before another submitted field of the same kind.
    ///
    /// The values parse and the other field resolves as for [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::before_or_equal("ends_on")]);
    /// ```
    pub fn before_or_equal(field: impl Into<String>) -> Self {
        Self::new(Kind::BeforeOrEqual(field.into()))
    }

    /// Requires a date or timestamp equal to another submitted field of the same kind.
    ///
    /// The other field resolves as for [`Rule::after`]. The comparison fails when the other field
    /// is missing or malformed, or when one value is a date and the other a timestamp.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("confirmed_at", [Rule::date_equals("starts_at")]);
    /// ```
    pub fn date_equals(field: impl Into<String>) -> Self {
        Self::new(Kind::DateEquals(field.into()))
    }

    /// Requires a single email address, including international local parts and domains.
    ///
    /// The rule rejects display names, comments, domain literals, and control characters. The
    /// local part may be up to 64 UTF-8 bytes. The full address may be up to 254 bytes after the
    /// rule converts its domain to ASCII for checking. The rule doesn't change the input.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("email", [Rule::required(), Rule::email()]);
    /// ```
    #[must_use]
    pub const fn email() -> Self {
        Self::new(Kind::Email)
    }

    /// Requires an absolute URL with a host and one of these schemes.
    ///
    /// Schemes compare without regard to case. An empty list accepts no URLs. The rule doesn't
    /// change the submitted string or repair malformed syntax.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new()
    ///     .field("website", [Rule::url(["http", "https"])])
    ///     .field("callback", [Rule::url(["https"])]);
    /// ```
    pub fn url(schemes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::UrlSchemes(schemes.into_iter().map(Into::into).collect()))
    }

    /// Requires a UUID in canonical form, of this version. Pass a version from 1 through 8, or 0
    /// for the nil UUID. `None` accepts any version, including the nil and max UUIDs. Any other
    /// version number fails validation instead of panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Account {
    ///     #[validate(required, uuid(7))]
    ///     id: uuid::Uuid,
    /// }
    ///
    /// let rules = Rules::new()
    ///     .field("id", [Rule::required(), Rule::uuid(7)])
    ///     .field("parent_id", [Rule::uuid(None)]);
    /// ```
    #[must_use]
    pub fn uuid(version: impl Into<Option<u8>>) -> Self {
        Self::new(Kind::Uuid(version.into()))
    }

    /// Requires a ULID in canonical form, in either case.
    #[must_use]
    pub const fn ulid() -> Self {
        Self::new(Kind::Ulid)
    }

    /// Requires an IPv4 or IPv6 address.
    #[must_use]
    pub const fn ip() -> Self {
        Self::new(Kind::Ip)
    }

    /// Requires an IPv4 address.
    #[must_use]
    pub const fn ipv4() -> Self {
        Self::new(Kind::Ipv4)
    }

    /// Requires an IPv6 address.
    #[must_use]
    pub const fn ipv6() -> Self {
        Self::new(Kind::Ipv6)
    }

    /// Requires a MAC address whose groups are separated by colons, hyphens, or dots.
    #[must_use]
    pub const fn mac_address() -> Self {
        Self::new(Kind::MacAddress)
    }

    /// Requires a `#` followed by 3, 4, 6, or 8 hexadecimal digits.
    #[must_use]
    pub const fn hex_color() -> Self {
        Self::new(Kind::HexColor)
    }

    /// Requires a string that holds valid JSON, including a scalar such as `null` or `12`.
    #[must_use]
    pub const fn json() -> Self {
        Self::new(Kind::Json)
    }

    /// Requires a string in canonical padded Base64 encoding.
    #[must_use]
    pub const fn base64() -> Self {
        Self::new(Kind::Base64)
    }

    /// Compiles a [regex](https://docs.rs/regex) that a submitted string or number must match.
    ///
    /// The pattern may match anywhere in the text, so use anchors such as `\A` and `\z` to match
    /// the whole value. To reuse the compiled pattern, keep the rule or clone it.
    ///
    /// # Errors
    ///
    /// Returns the regex compilation error when the pattern is invalid or unsupported.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("code", [Rule::regex(r"\A[A-Z]{3}-[0-9]{4}\z")?]);
    /// # Ok::<(), laravel::validation::regex::Error>(())
    /// ```
    ///
    /// In a derive attribute, an invalid pattern fails to compile:
    ///
    /// ```compile_fail
    /// #[derive(laravel::validation::Validate)]
    /// struct Coupon {
    ///     #[validate(regex("["))]
    ///     code: String,
    /// }
    /// ```
    pub fn regex(pattern: impl AsRef<str>) -> Result<Self, regex::Error> {
        regex::Regex::new(pattern.as_ref()).map(Self::from)
    }

    /// Compiles a [regex](https://docs.rs/regex) that a submitted string or number must not
    /// match. A value that's neither a string nor a number fails, even though the pattern doesn't
    /// match it.
    ///
    /// # Errors
    ///
    /// Returns the regex compilation error when the pattern is invalid or unsupported.
    ///
    /// ```
    /// use laravel::validation::Rule;
    ///
    /// let rule = Rule::not_regex(r"(?i)admin|root")?;
    /// # Ok::<(), laravel::validation::regex::Error>(())
    /// ```
    pub fn not_regex(pattern: impl AsRef<str>) -> Result<Self, regex::Error> {
        regex::Regex::new(pattern.as_ref()).map(|pattern| Self::new(Kind::NotRegex(pattern)))
    }

    /// Requires a value that is present, not null, and not empty. Zero and `false` pass.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("name", [Rule::required(), Rule::string(), Rule::max_length(100)]);
    /// ```
    #[must_use]
    pub const fn required() -> Self {
        Self::new(Kind::Required)
    }

    /// Requires a nonempty value when the field is submitted. The rule passes when the field is
    /// missing.
    #[must_use]
    pub const fn filled() -> Self {
        Self::new(Kind::Filled)
    }

    /// Requires the field to be submitted. A submitted null or empty value passes.
    #[must_use]
    pub const fn present() -> Self {
        Self::new(Kind::Present)
    }

    /// Requires the field to be missing. A submitted null fails.
    #[must_use]
    pub const fn missing() -> Self {
        Self::new(Kind::Missing)
    }

    /// Requires the field to be missing or empty.
    #[must_use]
    pub const fn prohibited() -> Self {
        Self::new(Kind::Prohibited)
    }

    /// Requires `"yes"`, `"on"`, `"1"`, `1`, `true`, or `"true"`.
    #[must_use]
    pub const fn accepted() -> Self {
        Self::new(Kind::Accepted)
    }

    /// Requires `"no"`, `"off"`, `"0"`, `0`, `false`, or `"false"`.
    #[must_use]
    pub const fn declined() -> Self {
        Self::new(Kind::Declined)
    }

    /// Requires the logged-in user's password, such as on a form that changes it. Guests fail.
    ///
    /// The rule checks the session guard's user, so it reads the request. Validate input with this
    /// rule through [`Valid`](super::Valid) or [`Request::validate`](crate::http::Request::validate).
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("current_password", [Rule::required(), Rule::current_password()]);
    /// ```
    #[must_use]
    pub const fn current_password() -> Self {
        Self::new(Kind::CurrentPassword)
    }

    /// Requires a password that meets the application's [`PasswordRule`](super::PasswordRule), such
    /// as at least 8 characters with a number. A value that misses several requirements gets a
    /// message for each one.
    ///
    /// For other requirements on one field, convert a `PasswordRule` instead, as in
    /// `Rule::from(PasswordRule::min(12).symbols())`.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("password", [Rule::required(), Rule::password(), Rule::confirmed()]);
    /// ```
    #[must_use]
    pub const fn password() -> Self {
        Self::new(Kind::StrongPassword(None))
    }

    /// Requires an uploaded file.
    ///
    /// The file rules check the files that the request uploaded under the field's name. For a list
    /// such as `photos[]`, every file must pass. An uploaded file counts as a value for
    /// [`Rule::required`] and the other presence rules.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("resume", [Rule::required(), Rule::file(), Rule::max_kilobytes(5120)]);
    /// ```
    #[must_use]
    pub const fn file() -> Self {
        Self::new(Kind::File)
    }

    /// Requires an uploaded JPEG, PNG, GIF, BMP, or WebP image. The rule reads the file's content,
    /// not its name. It rejects SVG, because an SVG file can carry scripts.
    #[must_use]
    pub const fn image() -> Self {
        Self::new(Kind::Image)
    }

    /// Requires an uploaded file whose content is one of these types.
    ///
    /// Name each type by its extension, such as `pdf` or `zip`, by its MIME type, such as
    /// `application/pdf`, or by a family of MIME types, such as `video/*`. Names ignore case, and
    /// `jpg` and `jpeg` name the same format. The rule reads the file's content, not its name, so
    /// it can't recognize formats without a signature, such as plain text or CSV. Use
    /// [`Rule::extensions`] for those formats.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("attachment", [Rule::required(), Rule::mimes(["pdf", "image/*"])]);
    /// ```
    pub fn mimes(types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::Mimes(types.into_iter().map(Into::into).collect()))
    }

    /// Requires an uploaded file whose name on the user's computer ends with one of these
    /// extensions, in any case. The user chooses the file's name, so pair this rule with
    /// [`Rule::mimes`] when the format has a signature.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("contacts", [Rule::required(), Rule::extensions(["csv", "txt"])]);
    /// ```
    pub fn extensions(extensions: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::Extensions(extensions.into_iter().map(Into::into).collect()))
    }

    /// Requires an uploaded file of at least this many kilobytes, of 1,024 bytes each. For a list,
    /// every file must pass.
    #[must_use]
    pub const fn min_kilobytes(min: usize) -> Self {
        Self::new(Kind::MinKilobytes(min))
    }

    /// Allows an uploaded file of at most this many kilobytes, of 1,024 bytes each. For a list,
    /// every file must pass.
    #[must_use]
    pub const fn max_kilobytes(max: usize) -> Self {
        Self::new(Kind::MaxKilobytes(max))
    }

    /// Requires a nonempty value when another field has a given value.
    ///
    /// An array, vector, or slice matches any of its values. For example, `[1, 2]` matches
    /// either number. Use `serde_json::json!([1, 2])` to compare the entire array.
    ///
    /// A string matches only the exact same string. A boolean or number also matches input that
    /// the request decoder reads as that value, such as `"1"` for `1`. The rule passes when the
    /// other field is missing. The other `_if` and `_unless` rules treat a missing field as null.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .nullable("address")
    ///     .field("address", [Rule::required_if("delivery", "ship")]);
    ///
    /// let input = serde_json::from_value(json!({ "delivery": "ship" }))?;
    ///
    /// assert!(rules.validate(&input).await.is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn required_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::RequiredIf(field.into(), value.into().0))
    }

    /// Requires a nonempty value unless another field has a given value. The values compare as for
    /// [`Rule::required_if`].
    pub fn required_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::RequiredUnless(field.into(), value.into().0))
    }

    /// Requires a nonempty value when any of the named fields has a nonempty value.
    pub fn required_with(fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::RequiredWith(fields.into_iter().map(Into::into).collect()))
    }

    /// Requires a nonempty value when all of the named fields have nonempty values.
    pub fn required_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::RequiredWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Requires a nonempty value when any of the named fields is empty or missing.
    pub fn required_without(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::RequiredWithout(values.into_iter().map(Into::into).collect()))
    }

    /// Requires a nonempty value when all of the named fields are empty or missing.
    pub fn required_without_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::RequiredWithoutAll(values.into_iter().map(Into::into).collect()))
    }

    /// Requires a nonempty value when another field is accepted, as [`Rule::accepted`] checks.
    pub fn required_if_accepted(field: impl Into<String>) -> Self {
        Self::new(Kind::RequiredIfAccepted(field.into()))
    }

    /// Requires a nonempty value when another field is declined, as [`Rule::declined`] checks.
    pub fn required_if_declined(field: impl Into<String>) -> Self {
        Self::new(Kind::RequiredIfDeclined(field.into()))
    }

    /// Rejects a nonempty value when another field has a given value. The values compare as for
    /// [`Rule::required_if`].
    pub fn prohibited_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::ProhibitedIf(field.into(), value.into().0))
    }

    /// Requires an empty value unless another field has a given value. The values compare as for
    /// [`Rule::required_if`].
    pub fn prohibited_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::ProhibitedUnless(field.into(), value.into().0))
    }

    /// Requires an empty value when another field is accepted.
    pub fn prohibited_if_accepted(field: impl Into<String>) -> Self {
        Self::new(Kind::ProhibitedIfAccepted(field.into()))
    }

    /// Requires an empty value when another field is declined.
    pub fn prohibited_if_declined(field: impl Into<String>) -> Self {
        Self::new(Kind::ProhibitedIfDeclined(field.into()))
    }

    /// Requires the named fields to be empty when this field has a nonempty value.
    pub fn prohibits(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::Prohibits(values.into_iter().map(Into::into).collect()))
    }

    /// Requires an accepted value, as [`Rule::accepted`] checks, when another field has a given
    /// value. The values compare as for [`Rule::required_if`].
    pub fn accepted_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::AcceptedIf(field.into(), value.into().0))
    }

    /// Requires a declined value, as [`Rule::declined`] checks, when another field has a given
    /// value. The values compare as for [`Rule::required_if`].
    pub fn declined_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::DeclinedIf(field.into(), value.into().0))
    }

    /// Requires the field to be submitted when another field has a given value. The values compare
    /// as for [`Rule::required_if`].
    pub fn present_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::PresentIf(field.into(), value.into().0))
    }

    /// Requires the field to be submitted unless another field has a given value. The values
    /// compare as for [`Rule::required_if`].
    pub fn present_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::PresentUnless(field.into(), value.into().0))
    }

    /// Requires the field to be submitted when any of the named fields is submitted.
    pub fn present_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::PresentWith(values.into_iter().map(Into::into).collect()))
    }

    /// Requires the field to be submitted when all of the named fields are submitted.
    pub fn present_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::PresentWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Requires the field to be missing when another field has a given value. The values compare
    /// as for [`Rule::required_if`].
    pub fn missing_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::MissingIf(field.into(), value.into().0))
    }

    /// Requires the field to be missing unless another field has a given value. The values compare
    /// as for [`Rule::required_if`].
    pub fn missing_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self::new(Kind::MissingUnless(field.into(), value.into().0))
    }

    /// Requires the field to be missing when any of the named fields is submitted.
    pub fn missing_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::MissingWith(values.into_iter().map(Into::into).collect()))
    }

    /// Requires the field to be missing when all of the named fields are submitted.
    pub fn missing_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::MissingWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Requires at least this many entries in an array or object, or this many uploaded files. Other
    /// values fail with the `array` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("tags", [Rule::min_items(1), Rule::max_items(10)]);
    /// ```
    #[must_use]
    pub const fn min_items(min: usize) -> Self {
        Self::new(Kind::MinItems(min))
    }

    /// Allows at most this many entries in an array or object, or this many uploaded files. Other
    /// values fail with the `array` message.
    #[must_use]
    pub const fn max_items(max: usize) -> Self {
        Self::new(Kind::MaxItems(max))
    }

    /// Requires the values of a submitted array or object to differ from each other. Any other value
    /// fails with the `array` message.
    ///
    /// Typed items compare their decoded values, so `1` and `"1"` are the same item in a `Vec<u64>`.
    /// Untyped JSON values keep their types, so `1`, `1.0`, and `"1"` all differ in a
    /// `serde_json::Value`. Text compares case-sensitively. Items of your own type need `PartialEq`,
    /// `Eq`, and `Hash`; without them, validation fails with an error that names the type.
    #[must_use]
    pub const fn distinct() -> Self {
        Self::new(Kind::Distinct)
    }

    /// Requires a field to differ across the items of a submitted array or object, such as the email
    /// address of each invitee. Each duplicate gets an error under its own path, such as
    /// `invitees.1.email`. A value that isn't an array or object fails with the `array` message.
    ///
    /// Name the field as the request sends it, with dots to reach a nested field. Values compare as
    /// for [`Rule::distinct`]. The rule ignores items whose field is missing, null, or blank. A set
    /// drops equal items before this rule compares the rest.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new().field("invitees", [Rule::distinct_by("email")]);
    ///
    /// let input = serde_json::from_value(json!({
    ///     "invitees": [{ "email": "a@example.com" }, { "email": "a@example.com" }],
    /// }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(
    ///     errors.errors()["invitees.1.email"],
    ///     ["The invitees.1.email field has a duplicate value."],
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub fn distinct_by(field: impl Into<String>) -> Self {
        Self::new(Kind::DistinctBy(field.into()))
    }

    /// Requires a submitted array or object to contain every one of these values.
    ///
    /// The values compare as for [`Rule::distinct`]: typed items by their decoded values, untyped
    /// JSON values with their types, and text case-sensitively. Objects compare without regard to
    /// key order. A value listed twice needs only one match. An empty list accepts any array or
    /// object.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("roles", [Rule::contains(["editor", "reviewer"])]);
    /// let numbers = Rules::new().field("values", [Rule::contains([1, 2])]);
    /// ```
    pub fn contains(values: impl IntoIterator<Item = impl Into<RuleValue>>) -> Self {
        Self::new(Kind::Contains(values.into_iter().map(RuleValue::into_input).collect()))
    }

    /// Rejects a submitted array or object that contains any of these values.
    ///
    /// The values compare as for [`Rule::contains`]. An empty list accepts any array or object. The
    /// rule compares an object's values, not its keys.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("roles", [Rule::doesnt_contain(["admin", "root"])]);
    /// ```
    pub fn doesnt_contain(values: impl IntoIterator<Item = impl Into<RuleValue>>) -> Self {
        Self::new(Kind::DoesntContain(
            values.into_iter().map(RuleValue::into_input).collect(),
        ))
    }

    /// Requires an array, or an object whose keys count up from zero in submitted order.
    ///
    /// Every array and every empty object passes. An object's numeric keys must be written as
    /// plain decimal text, such as `"2"` rather than `"02"`.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Post {
    ///     #[validate(list, each(required))]
    ///     tags: Vec<String>,
    /// }
    ///
    /// let rules = Rules::new().field("tags", [Rule::list()]).each_value("tags", [Rule::required()]);
    /// ```
    #[must_use]
    pub const fn list() -> Self {
        Self::new(Kind::List)
    }

    /// Allows only these keys in a submitted object or array.
    ///
    /// Each key is a literal name, so a dot or an asterisk in it doesn't mean a path or a wildcard.
    /// Name array indexes as plain decimal text, such as `"0"`. An empty list accepts only an empty
    /// array or object. Custom messages may use the `:values` and `:unexpected` placeholders.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("preferences", [Rule::allowed_keys(["theme", "locale"])]);
    /// ```
    pub fn allowed_keys(keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::AllowedKeys(keys.into_iter().map(Into::into).collect()))
    }

    /// Requires a submitted object or array to have each of these keys.
    ///
    /// A key with a null or blank value still counts as present. Keys compare as for
    /// [`Rule::allowed_keys`]. An empty list accepts any array or object. The rule doesn't run when
    /// the field is missing, so add [`Rule::required`] to require the field itself.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("preferences", [Rule::required(), Rule::required_keys(["theme"])]);
    /// ```
    pub fn required_keys(keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new(Kind::RequiredKeys(keys.into_iter().map(Into::into).collect()))
    }

    /// Wraps an application or package rule so a [`Rules`](super::Rules) builder can list it with
    /// the built-in rules.
    ///
    /// ```
    /// use laravel::validation::{Field, Rule, RuleError, Rules, ValidationRule};
    ///
    /// struct Slug;
    ///
    /// impl ValidationRule for Slug {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         match field.value.and_then(|value| value.as_str()) {
    ///             Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
    ///             _ => Err(field.reject("The :attribute field must be a slug.")),
    ///         }
    ///     }
    /// }
    ///
    /// let rules = Rules::new().field("slug", [Rule::bail(), Rule::string(), Rule::custom(Slug)]);
    /// ```
    pub fn custom(rule: impl ValidationRule + 'static) -> Self {
        Self::new(Kind::Custom(CustomRule(Arc::new(rule))))
    }

    /// The type check the derive gives a `String` field without a `string` rule. It leaves null to
    /// decoding, which reports the non-optional field as required.
    #[doc(hidden)]
    #[must_use]
    pub const fn __string_type() -> Self {
        Self::new(Kind::StringType)
    }

    /// The check the derive gives a [`Password`](crate::hash::Password) field: a string of at most
    /// [`MAX_PASSWORD_BYTES`](crate::hash::MAX_PASSWORD_BYTES), so the password can be hashed. It marks
    /// the field's input as a password, and leaves null to decoding.
    #[doc(hidden)]
    #[must_use]
    pub const fn __password() -> Self {
        Self::new(Kind::Password)
    }

    /// The derive's form of a rule that a field's type implies, such as `uuid` for a `Uuid` field.
    /// The field's `invalid` message words the rule's failure.
    #[doc(hidden)]
    #[must_use]
    pub fn __implied_by_type(self) -> Self {
        Self {
            kind: Kind::FromType(Box::new(self.kind)),
            message: self.message,
        }
    }

    pub(super) const fn is_bail(&self) -> bool {
        matches!(self.kind, Kind::Bail)
    }

    pub(super) const fn is_confirmed(&self) -> bool {
        matches!(self.kind, Kind::Confirmed)
    }

    /// Whether this rule marks the field's input as a password, so `Debug` redacts it and a
    /// redirect doesn't flash it as old input.
    pub(super) const fn is_password(&self) -> bool {
        matches!(
            self.kind,
            Kind::Password | Kind::StrongPassword(_) | Kind::CurrentPassword
        )
    }

    /// Whether this rule checks a type or format prerequisite (used to produce format-specific
    /// messages such as `uuid`, `ip`, `date`, or `image` when decoding fails on that field).
    pub(super) fn is_format_or_type_rule(&self) -> bool {
        self.kind.is_format_or_type_rule()
    }

    /// Whether this rule reports its failures on the fields of a list's items, rather than on the list.
    pub(super) const fn reports_on_items(&self) -> bool {
        matches!(self.kind, Kind::DistinctBy(_))
    }

    /// The path and message of each failure: one for most rules, one per missed requirement for a
    /// password's strength unless a custom message is attached, and one per duplicate for
    /// [`distinct_by`](Self::distinct_by).
    pub(super) async fn failures(&self, field: &Field<'_>) -> crate::Result<Vec<(String, String)>> {
        let field = Field {
            message_override: self.message.as_deref().or(field.message_override),
            ..*field
        };
        let on_field = |message| (field.name.to_owned(), message);
        if let Kind::DistinctBy(path) = &self.kind {
            return Ok(super::collections::distinct_by(&field, path));
        }
        if let Kind::StrongPassword(rule) = &self.kind {
            let failures = super::passwords::strength(&field, *rule).boxed().await?;
            if field.message_override.is_some() {
                let combined = failures.into_iter().reduce(|mut combined, failure| {
                    combined.extend_replacements(failure);
                    combined
                });
                return Ok(combined
                    .iter()
                    .map(|failure| on_field(field.message(failure)))
                    .collect());
            }
            return Ok(failures
                .iter()
                .map(|failure| on_field(field.message(failure)))
                .collect());
        }
        match self.kind.validate(&field).await {
            Ok(()) => Ok(Vec::new()),
            Err(RuleError::Invalid(message)) => Ok(vec![on_field(message)]),
            Err(RuleError::Failed(error)) => Err(error),
        }
    }

    pub(super) const fn queries_database(&self) -> bool {
        matches!(self.kind, Kind::Database(_))
    }

    pub(super) fn date_formats(&self) -> Option<&[String]> {
        match &self.kind {
            Kind::DateFormat(formats) => Some(formats),
            _ => None,
        }
    }

    pub(super) const fn item_limit(&self) -> Option<usize> {
        match self.kind {
            Kind::MaxItems(max) => Some(max),
            _ => None,
        }
    }

    pub(super) fn stops_on_failure(&self) -> bool {
        !matches!(self.kind, Kind::Custom(_)) && self.kind.implicit()
    }
}

/// Framework-only [`Rule`] operations, unexported by `laravel`.
pub trait RuleInternals {
    /// Wraps a database rule, such as `unique` or `exists`.
    fn database(rule: impl DatabaseRule) -> Self;
}

impl RuleInternals for Rule {
    fn database(rule: impl DatabaseRule) -> Self {
        Self::new(Kind::Database(Arc::new(rule)))
    }
}

impl ValidationRule for Rule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let field = Field {
            message_override: self.message.as_deref().or(field.message_override),
            ..*field
        };
        self.kind.validate(&field).await
    }

    fn implicit(&self) -> bool {
        self.kind.implicit()
    }
}

/// A rule that queries the database, such as `unique` and `exists`. Those rules are defined in a
/// crate that depends on the database, so the validator runs them through this trait.
pub trait DatabaseRule: fmt::Debug + Send + Sync + 'static {
    /// Checks the field, and returns the failure's message, or `None` when the value passes.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    fn check<'a>(&'a self, field: &'a Field<'a>) -> BoxFuture<'a, crate::Result<Option<Message>>>;
}

/// Converts password requirements into a rule for one field, in place of the application's
/// defaults that [`Rule::password`] checks.
///
/// ```
/// use laravel::validation::{PasswordRule, Rule, Rules};
///
/// let rules = Rules::new().field("password", [Rule::required(), Rule::from(PasswordRule::min(12).symbols())]);
/// ```
impl From<super::PasswordRule> for Rule {
    fn from(rule: super::PasswordRule) -> Self {
        Self::new(Kind::StrongPassword(Some(rule)))
    }
}

/// Converts a [`Regex`] you built yourself, such as with [`RegexBuilder`](regex::RegexBuilder),
/// into a rule. Like [`Rule::regex`], the rule passes when the pattern matches anywhere in the
/// text.
///
/// ```
/// use laravel::validation::{Rule, regex::RegexBuilder};
///
/// let pattern = RegexBuilder::new(r"\A[a-z]+\z").size_limit(1 << 16).build()?;
/// let rule = Rule::from(pattern);
/// # Ok::<(), laravel::validation::regex::Error>(())
/// ```
///
/// [`Regex`]: regex::Regex
impl From<regex::Regex> for Rule {
    fn from(pattern: regex::Regex) -> Self {
        Self::new(Kind::Regex(pattern))
    }
}

impl Kind {
    fn is_format_or_type_rule(&self) -> bool {
        match self {
            Self::FromType(inner) => inner.is_format_or_type_rule(),
            Self::String
            | Self::StringType
            | Self::Password
            | Self::Uuid(_)
            | Self::Ulid
            | Self::Ip
            | Self::Ipv4
            | Self::Ipv6
            | Self::Date
            | Self::DateTime
            | Self::List
            | Self::File
            | Self::Image
            | Self::Mimes(_)
            | Self::Extensions(_) => true,
            _ => false,
        }
    }

    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        use super::presence::{
            accepted, all_empty, all_filled, all_present, any_empty, any_filled, any_present, declined,
            decoded_accepted, decoded_declined, empty, filled, missing, present,
        };
        use super::{collections, dates, files, numeric, presence, text};
        let failure = match self {
            Self::Bail => None,
            Self::Custom(rule) => return rule.0.validate(field).await,
            Self::FromType(rule) => {
                let field = Field {
                    from_type: true,
                    ..*field
                };
                return Box::pin(rule.validate(&field)).await;
            }

            Self::Required => presence::expect(field, "required", filled),
            Self::Filled => presence::filled_when_present(field),
            Self::Present => presence::expect(field, "present", present),
            Self::Missing => presence::expect(field, "missing", missing),
            Self::Prohibited => presence::expect(field, "prohibited", empty),
            Self::Accepted => presence::expect(field, "accepted", accepted),
            Self::Declined => presence::expect(field, "declined", declined),
            Self::Prohibits(others) => presence::prohibits(field, others),
            Self::RequiredIf(other, value) => presence::required_if(field, other, value),
            Self::AcceptedIf(other, value) => presence::if_equals(field, "accepted_if", other, value, accepted),
            Self::DeclinedIf(other, value) => presence::if_equals(field, "declined_if", other, value, declined),
            Self::PresentIf(other, value) => presence::if_equals(field, "present_if", other, value, present),
            Self::MissingIf(other, value) => presence::if_equals(field, "missing_if", other, value, missing),
            Self::ProhibitedIf(other, value) => presence::if_equals(field, "prohibited_if", other, value, empty),
            Self::RequiredUnless(other, value) => {
                presence::unless_equals(field, "required_unless", "values", other, value, filled)
            }
            Self::PresentUnless(other, value) => {
                presence::unless_equals(field, "present_unless", "value", other, value, present)
            }
            Self::MissingUnless(other, value) => {
                presence::unless_equals(field, "missing_unless", "value", other, value, missing)
            }
            Self::ProhibitedUnless(other, value) => {
                presence::unless_equals(field, "prohibited_unless", "values", other, value, empty)
            }
            Self::RequiredIfAccepted(other) => {
                presence::when_other(field, "required_if_accepted", other, decoded_accepted, filled)
            }
            Self::RequiredIfDeclined(other) => {
                presence::when_other(field, "required_if_declined", other, decoded_declined, filled)
            }
            Self::ProhibitedIfAccepted(other) => {
                presence::when_other(field, "prohibited_if_accepted", other, decoded_accepted, empty)
            }
            Self::ProhibitedIfDeclined(other) => {
                presence::when_other(field, "prohibited_if_declined", other, decoded_declined, empty)
            }
            Self::RequiredWith(others) => presence::with_others(field, "required_with", others, any_filled, filled),
            Self::RequiredWithAll(others) => {
                presence::with_others(field, "required_with_all", others, all_filled, filled)
            }
            Self::RequiredWithout(others) => {
                presence::with_others(field, "required_without", others, any_empty, filled)
            }
            Self::RequiredWithoutAll(others) => {
                presence::with_others(field, "required_without_all", others, all_empty, filled)
            }
            Self::PresentWith(others) => presence::with_others(field, "present_with", others, any_present, present),
            Self::PresentWithAll(others) => {
                presence::with_others(field, "present_with_all", others, all_present, present)
            }
            Self::MissingWith(others) => presence::with_others(field, "missing_with", others, any_present, missing),
            Self::MissingWithAll(others) => {
                presence::with_others(field, "missing_with_all", others, all_present, missing)
            }

            Self::String => (!field.decoded.is_string_like()).then(|| Message::rule("string")),
            Self::StringType => text::string_type(field).map(Message::implied_by_type),
            Self::Password => text::string_type(field)
                .or_else(|| text::password(field))
                .map(Message::implied_by_type),
            Self::MinLength(min) => text::min_length(field, *min),
            Self::MaxLength(max) => text::max_length(field, *max),
            Self::Ascii => text::string(field, "ascii", str::is_ascii),
            Self::Alpha => text::string(field, "alpha", text::alpha),
            Self::AlphaNum => text::string_or_number(field, "alpha_num", text::alpha_num),
            Self::AlphaDash => text::string_or_number(field, "alpha_dash", text::alpha_dash),
            Self::Lowercase => text::string(field, "lowercase", text::lowercase),
            Self::Uppercase => text::string(field, "uppercase", text::uppercase),
            Self::Email => text::string(field, "email", super::addresses::valid_email),
            Self::UrlSchemes(schemes) => text::string(field, "url", |s| super::addresses::valid_url(s, schemes)),
            Self::HexColor => text::string(field, "hex_color", text::hex_color),
            Self::Ip => text::string(field, "ip", text::ip),
            Self::Ipv4 => text::string(field, "ipv4", text::ipv4),
            Self::Ipv6 => text::string(field, "ipv6", text::ipv6),
            Self::MacAddress => text::string(field, "mac_address", text::mac_address),
            Self::Json => text::json(field),
            Self::Uuid(version) => text::string(field, "uuid", |s| text::valid_uuid(s, *version)),
            Self::Ulid => text::string(field, "ulid", text::ulid),
            Self::Regex(pattern) => text::string_or_number(field, "regex", |s| pattern.is_match(s)),
            Self::NotRegex(pattern) => text::string_or_number(field, "not_regex", |s| !pattern.is_match(s)),
            Self::Base64 => text::string(field, "base64", text::base64),
            Self::Digits(count) => text::digits(field, *count),
            Self::DigitsBetween(min, max) => text::digits_between(field, *min, *max),
            Self::MinDigits(min) => text::min_digits(field, *min),
            Self::MaxDigits(max) => text::max_digits(field, *max),
            Self::OneOf(values) => text::one_of(field, values),
            Self::NotOneOf(values) => text::not_one_of(field, values),
            Self::StartsWith(values) => text::prefix(field, "starts_with", values, true),
            Self::DoesntStartWith(values) => text::prefix(field, "doesnt_start_with", values, false),
            Self::EndsWith(values) => text::suffix(field, "ends_with", values, true),
            Self::DoesntEndWith(values) => text::suffix(field, "doesnt_end_with", values, false),
            Self::Same(other) => text::same(field, other),
            Self::Different(other) => text::different(field, other),
            Self::Confirmed => text::confirmed(field),
            // Erase auth and database futures so callers don't inherit their type depth...
            Self::CurrentPassword => super::passwords::current_password(field).boxed().await?,
            Self::StrongPassword(rule) => super::passwords::strength(field, *rule)
                .boxed()
                .await?
                .into_iter()
                .next(),
            Self::Database(rule) => rule.check(field).await?,

            Self::MinValue(min) => numeric::min_value(field, min),
            Self::MaxValue(max) => numeric::max_value(field, max),
            Self::Between { min, max } => numeric::between(field, min, max),
            Self::Gt(other) => numeric::compare(field, other, "gt", Ordering::is_gt),
            Self::Gte(other) => numeric::compare(field, other, "gte", Ordering::is_ge),
            Self::Lt(other) => numeric::compare(field, other, "lt", Ordering::is_lt),
            Self::Lte(other) => numeric::compare(field, other, "lte", Ordering::is_le),
            Self::Decimal(places) => numeric::decimal(field, *places, None),
            Self::DecimalBetween(min, max) => numeric::decimal(field, *min, Some(*max)),
            Self::MultipleOf(divisor) => numeric::multiple_of(field, divisor),

            Self::Date => dates::date(field),
            Self::DateTime => dates::datetime(field),
            Self::Timezone => dates::timezone(field),
            Self::DateFormat(formats) => dates::date_format(field, formats),
            Self::DateEquals(other) => dates::compare(field, other, "date_equals", Ordering::is_eq),
            Self::After(other) => dates::compare(field, other, "after", Ordering::is_gt),
            Self::AfterOrEqual(other) => dates::compare(field, other, "after_or_equal", Ordering::is_ge),
            Self::AfterToday => dates::against_today(field, "after_today", Ordering::is_gt),
            Self::TodayOrAfter => dates::against_today(field, "today_or_after", Ordering::is_ge),
            Self::BeforeToday => dates::against_today(field, "before_today", Ordering::is_lt),
            Self::TodayOrBefore => dates::against_today(field, "today_or_before", Ordering::is_le),
            Self::Before(other) => dates::compare(field, other, "before", Ordering::is_lt),
            Self::BeforeOrEqual(other) => dates::compare(field, other, "before_or_equal", Ordering::is_le),

            Self::MinItems(min) => collections::min_items(field, *min),
            Self::MaxItems(max) => collections::max_items(field, *max),
            Self::List => collections::list(field),
            Self::AllowedKeys(keys) => collections::allowed_keys(field, keys),
            Self::RequiredKeys(keys) => collections::required_keys(field, keys),
            Self::Contains(values) => collections::contains(field, values),
            Self::DoesntContain(values) => collections::doesnt_contain(field, values),
            Self::Distinct => collections::distinct(field),
            Self::DistinctBy(path) => {
                return match collections::distinct_by(field, path).into_iter().next() {
                    Some((_, message)) => Err(RuleError::invalid(message)),
                    None => Ok(()),
                };
            }

            Self::File => files::file(field),
            Self::Image => files::image(field),
            Self::Mimes(extensions) => files::mimes(field, extensions),
            Self::Extensions(extensions) => files::extensions(field, extensions),
            Self::MinKilobytes(min) => files::min_kilobytes(field, *min),
            Self::MaxKilobytes(max) => files::max_kilobytes(field, *max),
        };
        failure.map_or(Ok(()), |failure| Err(RuleError::invalid(field.message(&failure))))
    }

    fn implicit(&self) -> bool {
        match self {
            Self::Custom(rule) => rule.0.implicit(),
            Self::FromType(rule) => rule.implicit(),
            Self::Required
            | Self::RequiredIf(..)
            | Self::RequiredWith(_)
            | Self::Filled
            | Self::Present
            | Self::Missing
            | Self::Accepted
            | Self::Declined
            | Self::AcceptedIf(..)
            | Self::DeclinedIf(..)
            | Self::PresentIf(..)
            | Self::PresentUnless(..)
            | Self::MissingIf(..)
            | Self::MissingUnless(..)
            | Self::RequiredUnless(..)
            | Self::RequiredWithAll(_)
            | Self::RequiredWithout(_)
            | Self::RequiredWithoutAll(_)
            | Self::PresentWith(_)
            | Self::PresentWithAll(_)
            | Self::MissingWith(_)
            | Self::MissingWithAll(_)
            | Self::RequiredIfAccepted(_)
            | Self::RequiredIfDeclined(_) => true,
            Self::Bail
            | Self::Prohibited
            | Self::ProhibitedIf(..)
            | Self::ProhibitedUnless(..)
            | Self::ProhibitedIfAccepted(_)
            | Self::ProhibitedIfDeclined(_)
            | Self::Prohibits(_)
            | Self::Confirmed
            | Self::CurrentPassword
            | Self::StrongPassword(_)
            | Self::String
            | Self::StringType
            | Self::Password
            | Self::MinLength(_)
            | Self::MaxLength(_)
            | Self::Ascii
            | Self::Alpha
            | Self::AlphaNum
            | Self::AlphaDash
            | Self::Lowercase
            | Self::Uppercase
            | Self::Email
            | Self::UrlSchemes(_)
            | Self::HexColor
            | Self::Ip
            | Self::Ipv4
            | Self::Ipv6
            | Self::MacAddress
            | Self::Json
            | Self::Uuid(_)
            | Self::Ulid
            | Self::Regex(_)
            | Self::NotRegex(_)
            | Self::Base64
            | Self::Digits(_)
            | Self::DigitsBetween(..)
            | Self::MinDigits(_)
            | Self::MaxDigits(_)
            | Self::OneOf(_)
            | Self::NotOneOf(_)
            | Self::StartsWith(_)
            | Self::DoesntStartWith(_)
            | Self::EndsWith(_)
            | Self::DoesntEndWith(_)
            | Self::Same(_)
            | Self::Different(_)
            | Self::MinValue(_)
            | Self::MaxValue(_)
            | Self::Between { .. }
            | Self::Gt(_)
            | Self::Gte(_)
            | Self::Lt(_)
            | Self::Lte(_)
            | Self::Decimal(_)
            | Self::DecimalBetween(..)
            | Self::MultipleOf(_)
            | Self::Date
            | Self::DateTime
            | Self::Timezone
            | Self::DateFormat(_)
            | Self::DateEquals(_)
            | Self::After(_)
            | Self::AfterOrEqual(_)
            | Self::AfterToday
            | Self::TodayOrAfter
            | Self::BeforeToday
            | Self::TodayOrBefore
            | Self::Before(_)
            | Self::BeforeOrEqual(_)
            | Self::MinItems(_)
            | Self::MaxItems(_)
            | Self::List
            | Self::AllowedKeys(_)
            | Self::RequiredKeys(_)
            | Self::Contains(_)
            | Self::DoesntContain(_)
            | Self::Distinct
            | Self::DistinctBy(_)
            | Self::File
            | Self::Image
            | Self::Mimes(_)
            | Self::Extensions(_)
            | Self::MinKilobytes(_)
            | Self::MaxKilobytes(_)
            | Self::Database(_) => false,
        }
    }
}

#[derive(Clone)]
struct CustomRule(Arc<dyn ErasedRule>);

trait ErasedRule: Send + Sync {
    fn validate<'a>(&'a self, field: &'a Field<'_>) -> BoxFuture<'a, Result<(), RuleError>>;
    fn implicit(&self) -> bool;
}

impl<T: ValidationRule + 'static> ErasedRule for T {
    fn validate<'a>(&'a self, field: &'a Field<'_>) -> BoxFuture<'a, Result<(), RuleError>> {
        Box::pin(ValidationRule::validate(self, field))
    }

    fn implicit(&self) -> bool {
        ValidationRule::implicit(self)
    }
}

impl fmt::Debug for CustomRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CustomRule(..)")
    }
}

fn kind_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::Bail => "bail",
        Kind::Custom(_) => "custom",
        Kind::Required => "required",
        Kind::Filled => "filled",
        Kind::Present => "present",
        Kind::Missing => "missing",
        Kind::Prohibited => "prohibited",
        Kind::Accepted => "accepted",
        Kind::Declined => "declined",
        Kind::Prohibits(_) => "prohibits",
        Kind::RequiredIf(..) => "required_if",
        Kind::AcceptedIf(..) => "accepted_if",
        Kind::DeclinedIf(..) => "declined_if",
        Kind::PresentIf(..) => "present_if",
        Kind::MissingIf(..) => "missing_if",
        Kind::ProhibitedIf(..) => "prohibited_if",
        Kind::RequiredUnless(..) => "required_unless",
        Kind::PresentUnless(..) => "present_unless",
        Kind::MissingUnless(..) => "missing_unless",
        Kind::ProhibitedUnless(..) => "prohibited_unless",
        Kind::RequiredIfAccepted(_) => "required_if_accepted",
        Kind::RequiredIfDeclined(_) => "required_if_declined",
        Kind::ProhibitedIfAccepted(_) => "prohibited_if_accepted",
        Kind::ProhibitedIfDeclined(_) => "prohibited_if_declined",
        Kind::RequiredWith(_) => "required_with",
        Kind::RequiredWithAll(_) => "required_with_all",
        Kind::RequiredWithout(_) => "required_without",
        Kind::RequiredWithoutAll(_) => "required_without_all",
        Kind::PresentWith(_) => "present_with",
        Kind::PresentWithAll(_) => "present_with_all",
        Kind::MissingWith(_) => "missing_with",
        Kind::MissingWithAll(_) => "missing_with_all",
        Kind::String | Kind::StringType => "string",
        Kind::CurrentPassword => "current_password",
        Kind::Password | Kind::StrongPassword(_) => "password",
        Kind::FromType(inner) => kind_name(inner),
        Kind::MinLength(_) => "min_length",
        Kind::MaxLength(_) => "max_length",
        Kind::Ascii => "ascii",
        Kind::Alpha => "alpha",
        Kind::AlphaNum => "alpha_num",
        Kind::AlphaDash => "alpha_dash",
        Kind::Lowercase => "lowercase",
        Kind::Uppercase => "uppercase",
        Kind::Email => "email",
        Kind::UrlSchemes(_) => "url",
        Kind::HexColor => "hex_color",
        Kind::Ip => "ip",
        Kind::Ipv4 => "ipv4",
        Kind::Ipv6 => "ipv6",
        Kind::MacAddress => "mac_address",
        Kind::Json => "json",
        Kind::Uuid(_) => "uuid",
        Kind::Ulid => "ulid",
        Kind::Regex(_) => "regex",
        Kind::NotRegex(_) => "not_regex",
        Kind::Base64 => "base64",
        Kind::Digits(_) => "digits",
        Kind::DigitsBetween(..) => "digits_between",
        Kind::MinDigits(_) => "min_digits",
        Kind::MaxDigits(_) => "max_digits",
        Kind::OneOf(_) => "one_of",
        Kind::NotOneOf(_) => "not_one_of",
        Kind::StartsWith(_) => "starts_with",
        Kind::DoesntStartWith(_) => "doesnt_start_with",
        Kind::EndsWith(_) => "ends_with",
        Kind::DoesntEndWith(_) => "doesnt_end_with",
        Kind::Same(_) => "same",
        Kind::Different(_) => "different",
        Kind::Confirmed => "confirmed",
        Kind::Database(_) => "database",
        Kind::MinValue(_) => "min_value",
        Kind::MaxValue(_) => "max_value",
        Kind::Between { .. } => "between",
        Kind::Gt(_) => "gt",
        Kind::Gte(_) => "gte",
        Kind::Lt(_) => "lt",
        Kind::Lte(_) => "lte",
        Kind::Decimal(_) => "decimal",
        Kind::DecimalBetween(..) => "decimal_between",
        Kind::MultipleOf(_) => "multiple_of",
        Kind::Date => "date",
        Kind::DateTime => "date_time",
        Kind::Timezone => "timezone",
        Kind::DateFormat(_) => "date_format",
        Kind::DateEquals(_) => "date_equals",
        Kind::After(_) => "after",
        Kind::AfterOrEqual(_) => "after_or_equal",
        Kind::AfterToday => "after_today",
        Kind::TodayOrAfter => "today_or_after",
        Kind::BeforeToday => "before_today",
        Kind::TodayOrBefore => "today_or_before",
        Kind::Before(_) => "before",
        Kind::BeforeOrEqual(_) => "before_or_equal",
        Kind::MinItems(_) => "min_items",
        Kind::MaxItems(_) => "max_items",
        Kind::List => "list",
        Kind::AllowedKeys(_) => "allowed_keys",
        Kind::RequiredKeys(_) => "required_keys",
        Kind::Contains(_) => "contains",
        Kind::DoesntContain(_) => "doesnt_contain",
        Kind::Distinct | Kind::DistinctBy(_) => "distinct",
        Kind::File => "file",
        Kind::Image => "image",
        Kind::Mimes(_) => "mimes",
        Kind::Extensions(_) => "extensions",
        Kind::MinKilobytes(_) => "min_kilobytes",
        Kind::MaxKilobytes(_) => "max_kilobytes",
    }
}

fn kind_parameters(kind: &Kind) -> Vec<Value> {
    let texts = |values: &[String]| values.iter().map(|value| Value::from(value.as_str())).collect();
    let number = |number: &Number| {
        serde_json::from_str::<Value>(&number.to_string()).unwrap_or_else(|_| Value::from(number.to_string()))
    };
    let condition = |field: &str, condition: &RuleCondition| {
        let values: Vec<Value> = match condition {
            RuleCondition::Value(value) => value.to_json().into_iter().collect(),
            RuleCondition::Any(values) => values.iter().filter_map(InputValue::to_json).collect(),
        };
        vec![Value::from(field), Value::from(values)]
    };
    match kind {
        Kind::Prohibits(fields)
        | Kind::RequiredWith(fields)
        | Kind::RequiredWithAll(fields)
        | Kind::RequiredWithout(fields)
        | Kind::RequiredWithoutAll(fields)
        | Kind::PresentWith(fields)
        | Kind::PresentWithAll(fields)
        | Kind::MissingWith(fields)
        | Kind::MissingWithAll(fields)
        | Kind::UrlSchemes(fields)
        | Kind::OneOf(fields)
        | Kind::NotOneOf(fields)
        | Kind::StartsWith(fields)
        | Kind::DoesntStartWith(fields)
        | Kind::EndsWith(fields)
        | Kind::DoesntEndWith(fields)
        | Kind::DateFormat(fields)
        | Kind::AllowedKeys(fields)
        | Kind::RequiredKeys(fields)
        | Kind::Mimes(fields)
        | Kind::Extensions(fields) => texts(fields),
        Kind::RequiredIf(field, values)
        | Kind::AcceptedIf(field, values)
        | Kind::DeclinedIf(field, values)
        | Kind::PresentIf(field, values)
        | Kind::MissingIf(field, values)
        | Kind::ProhibitedIf(field, values)
        | Kind::RequiredUnless(field, values)
        | Kind::PresentUnless(field, values)
        | Kind::MissingUnless(field, values)
        | Kind::ProhibitedUnless(field, values) => condition(field, values),
        Kind::RequiredIfAccepted(field)
        | Kind::RequiredIfDeclined(field)
        | Kind::ProhibitedIfAccepted(field)
        | Kind::ProhibitedIfDeclined(field)
        | Kind::DistinctBy(field)
        | Kind::Same(field)
        | Kind::Different(field)
        | Kind::Gt(field)
        | Kind::Gte(field)
        | Kind::Lt(field)
        | Kind::Lte(field)
        | Kind::DateEquals(field)
        | Kind::After(field)
        | Kind::AfterOrEqual(field)
        | Kind::Before(field)
        | Kind::BeforeOrEqual(field) => vec![Value::from(field.as_str())],
        Kind::MinLength(size)
        | Kind::MaxLength(size)
        | Kind::Digits(size)
        | Kind::MinDigits(size)
        | Kind::MaxDigits(size)
        | Kind::Decimal(size)
        | Kind::MinItems(size)
        | Kind::MaxItems(size)
        | Kind::MinKilobytes(size)
        | Kind::MaxKilobytes(size) => vec![Value::from(*size)],
        Kind::DigitsBetween(min, max) | Kind::DecimalBetween(min, max) => vec![Value::from(*min), Value::from(*max)],
        Kind::Uuid(version) => version.iter().map(|version| Value::from(*version)).collect(),
        Kind::Regex(pattern) | Kind::NotRegex(pattern) => vec![Value::from(pattern.as_str())],
        Kind::MinValue(value) | Kind::MaxValue(value) | Kind::MultipleOf(value) => vec![number(value)],
        Kind::Between { min, max } => vec![number(min), number(max)],
        Kind::Contains(values) | Kind::DoesntContain(values) => values.iter().filter_map(InputValue::to_json).collect(),
        Kind::FromType(inner) => kind_parameters(inner),
        Kind::Bail
        | Kind::Custom(_)
        | Kind::Required
        | Kind::Filled
        | Kind::Present
        | Kind::Missing
        | Kind::Prohibited
        | Kind::Accepted
        | Kind::Declined
        | Kind::String
        | Kind::StringType
        | Kind::Password
        | Kind::CurrentPassword
        | Kind::StrongPassword(_)
        | Kind::Ascii
        | Kind::Alpha
        | Kind::AlphaNum
        | Kind::AlphaDash
        | Kind::Lowercase
        | Kind::Uppercase
        | Kind::Email
        | Kind::HexColor
        | Kind::Ip
        | Kind::Ipv4
        | Kind::Ipv6
        | Kind::MacAddress
        | Kind::Json
        | Kind::Ulid
        | Kind::Base64
        | Kind::Confirmed
        | Kind::Database(_)
        | Kind::Date
        | Kind::DateTime
        | Kind::Timezone
        | Kind::AfterToday
        | Kind::TodayOrAfter
        | Kind::BeforeToday
        | Kind::TodayOrBefore
        | Kind::List
        | Kind::Distinct
        | Kind::File
        | Kind::Image => Vec::new(),
    }
}
