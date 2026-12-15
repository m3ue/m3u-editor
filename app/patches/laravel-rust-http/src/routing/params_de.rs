use std::fmt;

use serde::de::{
    self, IntoDeserializer, Visitor,
    value::{MapDeserializer, SeqDeserializer},
};
use serde::forward_to_deserialize_any;

pub(super) struct Parameters<'a>(pub(super) &'a [(String, String)]);

#[derive(Debug)]
pub(super) struct Failure {
    pub(super) message: String,
    pub(super) programmer_error: bool,
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self {
            message: message.to_string(),
            programmer_error: false,
        }
    }

    fn missing_field(field: &'static str) -> Self {
        Self::programmer(format!("missing field `{field}`"))
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::programmer(format!("unknown field `{field}`"))
    }
}

impl Failure {
    fn programmer(message: String) -> Self {
        Self {
            message,
            programmer_error: true,
        }
    }

    fn arity(expected: usize, got: usize) -> Self {
        Self::programmer(format!("expected {expected} parameters, got {got}"))
    }

    fn unsupported<T>() -> Self {
        Self::programmer(format!("unsupported parameter type `{}`", std::any::type_name::<T>()))
    }
}

impl Parameters<'_> {
    fn count(&self, expected: usize) -> Result<(), Failure> {
        if self.0.len() == expected {
            Ok(())
        } else {
            Err(Failure::arity(expected, self.0.len()))
        }
    }
}

macro_rules! unsupported {
    ($($method:ident;)*) => { $(
        fn $method<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Failure> {
            Err(Failure::unsupported::<V::Value>())
        }
    )* };
}

macro_rules! scalar {
    ($($method:ident;)*) => { $(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
            self.count(1)?;
            Value(&self.0[0].1, None).$method(visitor)
        }
    )* };
}

impl<'de> de::Deserializer<'de> for Parameters<'de> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    scalar! {
        deserialize_bool; deserialize_i8; deserialize_i16; deserialize_i32; deserialize_i64; deserialize_i128;
        deserialize_u8; deserialize_u16; deserialize_u32; deserialize_u64; deserialize_u128;
        deserialize_f32; deserialize_f64; deserialize_char; deserialize_str; deserialize_string;
        deserialize_bytes; deserialize_byte_buf;
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_map(MapDeserializer::new(
            self.0.iter().map(|(name, value)| (name.as_str(), Value(value, None))),
        ))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_map(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_seq(SeqDeserializer::new(
            self.0.iter().map(|(name, value)| Value(value, Some(name))),
        ))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, length: usize, visitor: V) -> Result<V::Value, Failure> {
        if self.0.len() > length {
            return Err(Failure::arity(length, self.0.len()));
        }

        let present = self
            .0
            .iter()
            .map(|(name, value)| Element::Present(Value(value, Some(name))));
        let absent = (self.0.len()..length).map(|_| Element::Absent {
            expected: length,
            got: self.0.len(),
        });
        visitor.visit_seq(SeqDeserializer::new(present.chain(absent)))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        length: usize,
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_tuple(length, visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        if self.0.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.count(1)?;
        Value(&self.0[0].1, None).deserialize_enum(name, variants, visitor)
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    unsupported! { deserialize_identifier; deserialize_ignored_any; }
}

enum Element<'a> {
    Present(Value<'a>),
    Absent { expected: usize, got: usize },
}

impl<'de> IntoDeserializer<'de, Failure> for Element<'de> {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}

macro_rules! present {
    ($($method:ident($($argument:ident: $kind:ty),*);)*) => { $(
        fn $method<V: Visitor<'de>>(self, $($argument: $kind,)* visitor: V) -> Result<V::Value, Failure> {
            match self {
                Self::Present(value) => value.$method($($argument,)* visitor),
                Self::Absent { expected, got } => Err(Failure::arity(expected, got)),
            }
        }
    )* };
}

impl<'de> de::Deserializer<'de> for Element<'de> {
    type Error = Failure;

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self {
            Self::Present(value) => value.deserialize_option(visitor),
            Self::Absent { .. } => visitor.visit_none(),
        }
    }

    present! {
        deserialize_any(); deserialize_bool(); deserialize_i8(); deserialize_i16(); deserialize_i32();
        deserialize_i64(); deserialize_i128(); deserialize_u8(); deserialize_u16(); deserialize_u32();
        deserialize_u64(); deserialize_u128(); deserialize_f32(); deserialize_f64(); deserialize_char();
        deserialize_str(); deserialize_string(); deserialize_bytes(); deserialize_byte_buf(); deserialize_unit();
        deserialize_seq(); deserialize_map(); deserialize_identifier(); deserialize_ignored_any();
        deserialize_unit_struct(name: &'static str);
        deserialize_newtype_struct(name: &'static str);
        deserialize_tuple(length: usize);
        deserialize_tuple_struct(name: &'static str, length: usize);
        deserialize_struct(name: &'static str, fields: &'static [&'static str]);
        deserialize_enum(name: &'static str, variants: &'static [&'static str]);
    }
}

struct Value<'a>(&'a str, Option<&'a str>);

impl<'de> IntoDeserializer<'de, Failure> for Value<'de> {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}

macro_rules! parsed {
    ($($method:ident => $kind:ty, $visit:ident;)*) => { $(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
            let value = self.0.parse::<$kind>().map_err(de::Error::custom)?;
            visitor.$visit(value)
        }
    )* };
}

impl<'de> de::Deserializer<'de> for Value<'de> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_borrowed_str(self.0)
    }

    parsed! {
        deserialize_bool => bool, visit_bool;
        deserialize_i8 => i8, visit_i8; deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32; deserialize_i64 => i64, visit_i64;
        deserialize_i128 => i128, visit_i128;
        deserialize_u8 => u8, visit_u8; deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32; deserialize_u64 => u64, visit_u64;
        deserialize_u128 => u128, visit_u128;
        deserialize_f32 => f32, visit_f32; deserialize_f64 => f64, visit_f64;
        deserialize_char => char, visit_char;
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        visitor.visit_enum(serde::de::value::BorrowedStrDeserializer::<Failure>::new(self.0))
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_borrowed_bytes(self.0.as_bytes())
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, length: usize, visitor: V) -> Result<V::Value, Failure> {
        match (length, self.1) {
            (2, Some(name)) => visitor.visit_seq(SeqDeserializer::new(
                [Value(name, None), Value(self.0, None)].into_iter(),
            )),
            _ => Err(Failure::unsupported::<V::Value>()),
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _length: usize,
        _visitor: V,
    ) -> Result<V::Value, Failure> {
        Err(Failure::unsupported::<V::Value>())
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Failure> {
        Err(Failure::unsupported::<V::Value>())
    }

    unsupported! { deserialize_seq; deserialize_map; deserialize_identifier; }
    forward_to_deserialize_any! { str string byte_buf ignored_any }
}
