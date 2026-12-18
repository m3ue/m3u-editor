use std::fmt;
use std::sync::Arc;

use minijinja::value::{Kwargs, Object, ObjectRepr, Value, ValueKind, from_args};
use minijinja::{Error, ErrorKind, State};

use crate::view::{AttributeValue, Attributes, Html};

pub(super) fn attributes(given: Option<Value>) -> Result<Value, Error> {
    match given {
        Some(given) if given.downcast_object_ref::<TemplateAttributes>().is_some() => Ok(given),
        Some(given) if !given.is_undefined() && !given.is_none() => {
            let mut attributes = Attributes::new();
            insert_map(&mut attributes, &given)?;
            Ok(Value::from_object(TemplateAttributes(attributes)))
        }
        _ => Ok(Value::from_object(TemplateAttributes(Attributes::new()))),
    }
}

#[derive(Debug)]
pub(super) struct TemplateAttributes(Attributes);

impl TemplateAttributes {
    pub(super) fn markup(&self) -> String {
        self.0.to_string()
    }
}

impl Object for TemplateAttributes {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn is_true(self: &Arc<Self>) -> bool {
        !self.0.is_empty()
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }

    fn call_method(self: &Arc<Self>, _: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        let attributes = match method {
            "merge" => {
                let (map, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
                let mut defaults = Attributes::new();
                if let Some(map) = map {
                    insert_map(&mut defaults, &map)?;
                }
                for name in kwargs.args() {
                    insert(&mut defaults, name, &kwargs.get::<Value>(name)?)?;
                }
                self.0.merge(defaults)
            }
            "only" | "except" => {
                let names = super::strings(args)?;
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                if method == "only" {
                    self.0.only(&names)
                } else {
                    self.0.except(&names)
                }
            }
            "has" => {
                let (name,): (&str,) = from_args(args)?;
                return Ok(Value::from(self.0.has(name)));
            }
            "get" => {
                let (name,): (&str,) = from_args(args)?;
                return Ok(match self.0.get(name) {
                    Some(AttributeValue::Text(text)) => Value::from(text.as_str()),
                    Some(AttributeValue::Html(html)) => Value::from_safe_string(html.as_str().to_owned()),
                    Some(AttributeValue::Flag(flag)) => Value::from(*flag),
                    None => Value::from(()),
                });
            }
            _ => return Err(Error::from(ErrorKind::UnknownMethod)),
        };
        Ok(Value::from_object(Self(attributes)))
    }
}

fn insert_map(attributes: &mut Attributes, map: &Value) -> Result<(), Error> {
    if map.kind() != ValueKind::Map {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("attributes are a map of names and values, not {}", map.kind()),
        ));
    }
    for name in map.try_iter()? {
        let value = map.get_item(&name)?;
        insert(attributes, &name.to_string(), &value)?;
    }
    Ok(())
}

fn insert(attributes: &mut Attributes, name: &str, value: &Value) -> Result<(), Error> {
    let value = match value.kind() {
        ValueKind::Undefined | ValueKind::None => AttributeValue::Flag(false),
        ValueKind::Bool => AttributeValue::Flag(value.is_true()),
        ValueKind::String if value.is_safe() => AttributeValue::Html(Html::raw(value.to_string())),
        ValueKind::Seq | ValueKind::Map if name == "class" => AttributeValue::Text(classes(value)?.join(" ")),
        ValueKind::String | ValueKind::Number => AttributeValue::Text(value.to_string()),
        _ => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!(
                    "the attribute `{name}` is a {}: only `class` may be a list or map",
                    value.kind()
                ),
            ));
        }
    };
    attributes
        .insert(name, value)
        .map_err(|error| Error::new(ErrorKind::InvalidOperation, error.to_string()))
}

fn classes(value: &Value) -> Result<Vec<String>, Error> {
    let mut classes = Vec::new();
    match value.kind() {
        ValueKind::Map => push_map_classes(value, &mut classes)?,
        ValueKind::Seq => {
            for item in value.try_iter()? {
                match item.kind() {
                    ValueKind::Map => push_map_classes(&item, &mut classes)?,
                    ValueKind::Undefined | ValueKind::None => {}
                    ValueKind::Bool if !item.is_true() => {}
                    ValueKind::String | ValueKind::Number => classes.push(item.to_string()),
                    kind => {
                        return Err(Error::new(
                            ErrorKind::InvalidOperation,
                            format!("a class is a string, or a map of classes to conditions, not a {kind}"),
                        ));
                    }
                }
            }
        }
        _ => unreachable!("only sequences and maps are passed to `classes`"),
    }
    Ok(classes)
}

fn push_map_classes(map: &Value, classes: &mut Vec<String>) -> Result<(), Error> {
    for class in map.try_iter()? {
        if map.get_item(&class)?.is_true() {
            classes.push(class.to_string());
        }
    }
    Ok(())
}
