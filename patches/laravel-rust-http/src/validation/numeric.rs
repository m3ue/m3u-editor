use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use num_bigint::BigUint;

use super::Field;
use super::messages::{Message, display_value};
use crate::http::input::{InputNumber, InputValue};

/// A bound or divisor for the numeric rules, converted from a Rust integer or float.
///
/// An integer keeps its full precision, even `u64::MAX`. A float compares by the decimal text that
/// its `Display` implementation writes, so `0.1` is exactly one tenth. A rule with a NaN or
/// infinite bound fails validation instead of panicking.
///
/// ```
/// use laravel::validation::{Number, Rule, Rules};
///
/// let limit: Number = u64::MAX.into();
/// let rules = Rules::new().field("count", [Rule::max_value(limit)]);
/// ```
#[derive(Clone, Debug)]
pub struct Number {
    text: String,
    decimal: Option<Decimal>,
}

impl fmt::Display for Number {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

macro_rules! from_number {
    ($($kind:ty),* $(,)?) => {
        $(impl From<$kind> for Number {
            fn from(value: $kind) -> Self {
                let text = value.to_string();
                let decimal = Decimal::parse(&text);
                Self { text, decimal }
            }
        })*
    };
}

from_number!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Decimal {
    negative: bool,
    digits: String,
    magnitude: i128,
}

impl Decimal {
    pub(super) fn from_value(value: Option<&InputValue>) -> Option<Self> {
        use crate::http::input::InputKind;

        match value?.kind() {
            InputKind::String(text) => Self::parse(text),
            InputKind::Number(number) => Self::parse(number.as_str()),
            _ => None,
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let negative = text.starts_with('-');
        let text = text.strip_prefix(['+', '-']).unwrap_or(text);
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, parse_exponent(exponent)?),
            None => (text, 0),
        };
        let (integer, fraction) = match mantissa.split_once('.') {
            Some((integer, fraction)) => {
                if fraction.contains('.') {
                    return None;
                }
                (integer, fraction)
            }
            None => (mantissa, ""),
        };
        if (integer.is_empty() && fraction.is_empty())
            || !integer.bytes().all(|byte| byte.is_ascii_digit())
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let fractional = fraction.len();
        let mut combined = String::with_capacity(integer.len() + fraction.len());
        combined.push_str(integer);
        combined.push_str(fraction);
        let digits = combined.trim_start_matches('0');
        let magnitude = if digits.is_empty() {
            0
        } else {
            i128::from(exponent) - fractional as i128 + digits.len() as i128
        };
        Some(Self {
            negative: negative && !digits.is_empty(),
            digits: digits.trim_end_matches('0').to_owned(),
            magnitude,
        })
    }

    fn compare(&self, other: &Self) -> Ordering {
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let absolute = match (self.digits.is_empty(), other.digits.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            // Digits have no trailing zeros, so text order matches numeric order at equal magnitude...
            (false, false) => self
                .magnitude
                .cmp(&other.magnitude)
                .then_with(|| self.digits.cmp(&other.digits)),
        };
        if self.negative { absolute.reverse() } else { absolute }
    }

    pub(super) fn canonical_text(&self) -> Option<String> {
        if self.digits.is_empty() {
            return Some("0".to_owned());
        }
        // Keep formatting bounded for extreme scientific exponents...
        if self.magnitude.abs() > 1024 || self.digits.len() > 1024 {
            return None;
        }
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        if self.magnitude <= 0 {
            out.push_str("0.");
            let leading_zeros = usize::try_from(-self.magnitude).ok()?;
            for _ in 0..leading_zeros {
                out.push('0');
            }
            out.push_str(&self.digits);
        } else {
            let int_digits = usize::try_from(self.magnitude).ok()?;
            if int_digits >= self.digits.len() {
                out.push_str(&self.digits);
                for _ in 0..(int_digits - self.digits.len()) {
                    out.push('0');
                }
            } else {
                out.push_str(&self.digits[..int_digits]);
                out.push('.');
                out.push_str(&self.digits[int_digits..]);
            }
        }
        Some(out)
    }

    fn multiple_of(&self, divisor: &Self) -> bool {
        if divisor.digits.is_empty() {
            return false;
        }
        if self.digits.is_empty() {
            return true;
        }
        let exponent =
            (self.magnitude - self.digits.len() as i128) - (divisor.magnitude - divisor.digits.len() as i128);
        if exponent < 0 {
            return false;
        }
        let Some(denominator) = BigUint::parse_bytes(divisor.digits.as_bytes(), 10) else {
            return false;
        };
        let remainder = digits_mod(&self.digits, &denominator);
        if remainder == BigUint::default() {
            return true;
        }
        let factor = BigUint::from(10u8).modpow(&BigUint::from(exponent as u128), &denominator);
        (remainder * factor % denominator) == BigUint::default()
    }
}

fn digits_mod(digits: &str, modulus: &BigUint) -> BigUint {
    if let Ok(modulus) = u64::try_from(modulus) {
        let modulus = u128::from(modulus);
        let remainder = digits.as_bytes().chunks(18).fold(0_u128, |remainder, chunk| {
            let (value, scale) = parse_digit_chunk(chunk);
            (remainder * u128::from(scale) + u128::from(value)) % modulus
        });
        return BigUint::from(remainder);
    }

    digits
        .as_bytes()
        .chunks(18)
        .fold(BigUint::default(), |remainder, chunk| {
            let (value, scale) = parse_digit_chunk(chunk);
            (remainder * scale + value) % modulus
        })
}

fn parse_digit_chunk(chunk: &[u8]) -> (u64, u64) {
    let mut value = 0_u64;
    let mut scale = 1_u64;
    for &byte in chunk {
        value = value * 10 + u64::from(byte - b'0');
        scale *= 10;
    }
    (value, scale)
}

fn parse_exponent(text: &str) -> Option<i64> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<i64>().ok()
}

pub(super) fn same_number(left: &InputNumber, right: &InputNumber) -> bool {
    if left.is_f64() != right.is_f64() {
        return false;
    }
    match (Decimal::parse(left.as_str()), Decimal::parse(right.as_str())) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

pub(super) fn decimal(field: &Field<'_>, min: usize, max: Option<usize>) -> Option<Message> {
    // Check raw numeric text when submitted so trailing zeros (`12.00` on `f64`) are preserved...
    let text = match field.value.map(InputValue::kind) {
        Some(crate::http::input::InputKind::String(text)) => Some(Cow::Borrowed(text)),
        Some(crate::http::input::InputKind::Number(number)) => Some(Cow::Borrowed(number.as_str())),
        Some(_) => None,
        None => field.decoded.numeric_or_text(),
    };
    let valid = text.is_some_and(|text| {
        if Decimal::parse(&text).is_none() {
            return false;
        }
        let unsigned = text.strip_prefix(['+', '-']).unwrap_or(&text);
        let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        integer
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
            && (min..=max.unwrap_or(min)).contains(&fraction.len())
    });
    (!valid).then(|| {
        let places = max.map_or_else(|| min.to_string(), |max| format!("{min}-{max}"));
        Message::rule("decimal").with("decimal", places)
    })
}

pub(super) fn multiple_of(field: &Field<'_>, divisor: &Number) -> Option<Message> {
    let valid = field
        .decoded
        .as_rule_decimal()
        .zip(divisor.decimal.as_ref())
        .is_some_and(|(value, divisor)| value.multiple_of(divisor));
    (!valid).then(|| Message::rule("multiple_of").with("value", divisor.to_string()))
}

pub(super) fn min_value(field: &Field<'_>, min: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!at_least(&value, min)).then(|| Message::rule("min_value").with("min", min.to_string()))
    })
}

pub(super) fn max_value(field: &Field<'_>, max: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!at_most(&value, max)).then(|| Message::rule("max_value").with("max", max.to_string()))
    })
}

pub(super) fn between(field: &Field<'_>, min: &Number, max: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!(at_least(&value, min) && at_most(&value, max))).then(|| {
            Message::rule("between")
                .with("min", min.to_string())
                .with("max", max.to_string())
        })
    })
}

pub(super) fn compare(
    field: &Field<'_>,
    other: &str,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
) -> Option<Message> {
    numeric(field, |value| {
        let other_decoded = field.other_decoded(other);
        let reference = field.get(other);
        let number = if field.other_is_present(other) {
            other_decoded.as_rule_decimal()
        } else {
            None
        };
        let order = number.as_ref().map(|other| value.compare(other));
        (!order.is_some_and(expected)).then(|| {
            let label = field.other_label(other);
            let display = match (number, reference) {
                (Some(_), Some(value)) if value.is_string() => value.as_str().unwrap_or_default().trim().to_owned(),
                (Some(_), Some(value)) if value.is_number() => display_value(value),
                (Some(_), None) => other_decoded.display_for_message(None),
                _ => label.clone(),
            };
            Message::rule(rule).with("value", display).with("other", label)
        })
    })
}

fn numeric(field: &Field<'_>, check: impl FnOnce(Decimal) -> Option<Message>) -> Option<Message> {
    match field.decoded.as_rule_decimal() {
        Some(value) => check(value),
        None => Some(Message::rule("numeric").implied_by_type()),
    }
}

fn at_least(value: &Decimal, bound: &Number) -> bool {
    bound.decimal.as_ref().is_some_and(|bound| value.compare(bound).is_ge())
}

fn at_most(value: &Decimal, bound: &Number) -> bool {
    bound.decimal.as_ref().is_some_and(|bound| value.compare(bound).is_le())
}
