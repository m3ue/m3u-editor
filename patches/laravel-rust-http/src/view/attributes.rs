use std::fmt;

use super::Html;
use crate::error::Result;
use crate::html::escape_into;

/// The attributes of an element, such as the attributes a component receives. They display as
/// HTML, with each value escaped unless it's [`Html`]. In templates, the function is
/// `attributes(..)`.
///
/// A component [merges](Self::merge) its defaults with the attributes it receives. Given classes
/// and styles are added to the defaults, and other given attributes replace the defaults.
///
/// ```
/// use laravel::view::Attributes;
///
/// let mut given = Attributes::new();
/// given.insert("class", "mr-2")?;
/// given.insert("type", "submit")?;
/// given.insert("disabled", true)?;
///
/// let mut defaults = Attributes::new();
/// defaults.insert("type", "button")?;
/// defaults.insert("class", "btn")?;
///
/// assert_eq!(
///     given.merge(defaults).to_string(),
///     r#"type="submit" class="btn mr-2" disabled"#,
/// );
/// # Ok::<(), laravel::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attributes(Vec<(String, AttributeValue)>);

/// The value of one of an element's [`Attributes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributeValue {
    /// Text, escaped when it's displayed.
    Text(String),
    /// Markup, displayed as written, except for `"`, which can't appear in a quoted attribute.
    Html(Html),
    /// A flag. `true` displays the attribute's bare name, such as `disabled`, and `false` leaves
    /// the attribute out.
    Flag(bool),
}

impl Attributes {
    /// Creates an empty set of attributes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets an attribute. An existing attribute keeps its position, and a new one is added last.
    ///
    /// # Errors
    ///
    /// Fails with a `500` when the name isn't a valid attribute name, such as a name with a space
    /// or a quote. Names can't be escaped, so such a name could inject attributes of its own.
    pub fn insert(&mut self, name: &str, value: impl Into<AttributeValue>) -> Result<()> {
        if !crate::html::is_attribute_name(name) {
            return Err(crate::error::fail(format!("`{name}` isn't a valid attribute name")));
        }
        let value = value.into();
        match self.position(name) {
            Some(index) => self.0[index].1 = value,
            None => self.0.push((name.to_owned(), value)),
        }
        Ok(())
    }

    /// The value of the attribute `name`, or `None` when the attribute isn't set.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&AttributeValue> {
        self.position(name).map(|index| &self.0[index].1)
    }

    /// Whether an attribute with this name is set.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    /// Whether there are no attributes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The attributes' names and values, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &AttributeValue)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Returns only the attributes with the given names.
    #[must_use]
    pub fn only(&self, names: &[&str]) -> Self {
        self.filter(|name| names.contains(&name))
    }

    /// Returns the attributes except those with the given names.
    #[must_use]
    pub fn except(&self, names: &[&str]) -> Self {
        self.filter(|name| !names.contains(&name))
    }

    /// Returns these attributes merged with a component's defaults.
    ///
    /// A given `class` or `style` is added to its default. Given classes follow the default
    /// classes, skipping any that are already there. Given styles follow the default styles, and
    /// each style ends with `;`. Other given attributes replace their defaults. The defaults come
    /// first, in their order, followed by the remaining given attributes.
    #[must_use]
    pub fn merge(&self, defaults: Self) -> Self {
        let mut merged = defaults;
        for (name, value) in &self.0 {
            match merged.position(name) {
                Some(index) => {
                    let default = &merged.0[index].1;
                    merged.0[index].1 = match name.as_str() {
                        "class" | "style" => append(name, default, value),
                        _ => value.clone(),
                    };
                }
                None => merged.0.push((name.clone(), value.clone())),
            }
        }
        merged
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(existing, _)| existing == name)
    }

    fn filter(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self(self.0.iter().filter(|(name, _)| keep(name)).cloned().collect())
    }
}

impl fmt::Display for Attributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut markup = String::new();
        for (name, value) in &self.0 {
            if matches!(value, AttributeValue::Flag(false)) {
                continue;
            }
            if !markup.is_empty() {
                markup.push(' ');
            }
            match value {
                AttributeValue::Flag(_) => markup.push_str(name),
                AttributeValue::Text(text) => {
                    markup.push_str(name);
                    markup.push_str("=\"");
                    escape_into(text, &mut markup);
                    markup.push('"');
                }
                AttributeValue::Html(html) => {
                    markup.push_str(name);
                    markup.push_str("=\"");
                    markup.push_str(&html.as_str().replace('"', "&quot;"));
                    markup.push('"');
                }
            }
        }
        f.write_str(&markup)
    }
}

impl From<Attributes> for Html {
    fn from(attributes: Attributes) -> Self {
        Self::raw(attributes.to_string())
    }
}

impl From<&str> for AttributeValue {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for AttributeValue {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<Html> for AttributeValue {
    fn from(html: Html) -> Self {
        Self::Html(html)
    }
}

impl From<bool> for AttributeValue {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

/// `None` leaves the attribute out, as `false` does.
impl<T: Into<Self>> From<Option<T>> for AttributeValue {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Flag(false), Into::into)
    }
}

fn append(name: &str, default: &AttributeValue, given: &AttributeValue) -> AttributeValue {
    use AttributeValue::{Flag, Html as Markup, Text};

    let markup = |value: &AttributeValue| match value {
        Text(text) => crate::html::escape(text),
        Markup(html) => html.as_str().to_owned(),
        Flag(_) => String::new(),
    };

    match (default, given) {
        (_, Flag(false)) => default.clone(),
        (Flag(_), _) | (_, Flag(_)) => given.clone(),
        (Text(default), Text(given)) => Text(join(name, default, given)),
        _ => Markup(Html::raw(join(name, &markup(default), &markup(given)))),
    }
}

fn join(name: &str, default: &str, given: &str) -> String {
    if name == "class" {
        let mut classes: Vec<&str> = Vec::new();
        for class in default.split_whitespace().chain(given.split_whitespace()) {
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        return classes.join(" ");
    }

    let styles: Vec<String> = [default, given]
        .into_iter()
        .map(str::trim)
        .filter(|style| !style.is_empty())
        .map(|style| {
            if style.ends_with(';') {
                style.to_owned()
            } else {
                format!("{style};")
            }
        })
        .collect();
    styles.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attributes(entries: &[(&str, AttributeValue)]) -> Attributes {
        let mut attributes = Attributes::new();
        for (name, value) in entries {
            attributes.insert(name, value.clone()).unwrap();
        }
        attributes
    }

    fn text(value: &str) -> AttributeValue {
        AttributeValue::from(value)
    }

    #[test]
    fn flags_display_their_name_or_nothing() {
        let attributes = attributes(&[
            ("disabled", true.into()),
            ("hidden", false.into()),
            ("title", None::<&str>.into()),
            ("x-data", true.into()),
        ]);

        assert_eq!(attributes.to_string(), "disabled x-data");
    }

    #[test]
    fn names_that_could_add_attributes_are_errors() {
        let mut attributes = Attributes::new();

        for name in ["", "a b", "a\"", "a'", "a>", "a/", "a=b", "a\n"] {
            assert!(attributes.insert(name, "x").is_err(), "{name:?}");
        }
        for name in [
            "data-id",
            "@click",
            ":class",
            "x-on:click.prevent",
            "aria-label",
            "hx-post",
        ] {
            assert!(attributes.insert(name, "x").is_ok(), "{name:?}");
        }
    }

    #[test]
    fn inserting_again_keeps_the_place() {
        let attributes = attributes(&[("id", text("a")), ("class", text("b")), ("id", text("c"))]);

        assert_eq!(attributes.to_string(), r#"id="c" class="b""#);
    }

    #[test]
    fn merging_adds_classes_and_styles_and_replaces_the_rest() {
        let given = attributes(&[
            ("style", text("color: red")),
            ("data-id", text("5")),
            ("class", text("mr-2 btn")),
            ("type", text("submit")),
        ]);
        let defaults = attributes(&[
            ("type", text("button")),
            ("class", text("btn px-4")),
            ("style", text("font-weight: bold;")),
        ]);

        assert_eq!(
            given.merge(defaults).to_string(),
            r#"type="submit" class="btn px-4 mr-2" style="font-weight: bold; color: red;" data-id="5""#
        );
    }

    #[test]
    fn merged_text_is_escaped_once() {
        let given = attributes(&[("class", text("a&b"))]);
        let defaults = attributes(&[("class", text("<c>"))]);

        let merged = given.merge(defaults);

        assert_eq!(merged.get("class"), Some(&text("<c> a&b")));
        assert_eq!(merged.to_string(), r#"class="&lt;c&gt; a&amp;b""#);
    }

    #[test]
    fn merged_markup_stays_markup() {
        let given = attributes(&[("class", AttributeValue::from(Html::raw("a&amp;b")))]);
        let defaults = attributes(&[("class", text("<c>"))]);

        assert_eq!(given.merge(defaults).to_string(), r#"class="&lt;c&gt; a&amp;b""#);
    }

    #[test]
    fn a_class_left_out_keeps_the_default() {
        let given = attributes(&[("class", false.into()), ("hidden", false.into())]);
        let defaults = attributes(&[("class", text("btn")), ("hidden", true.into())]);

        assert_eq!(given.merge(defaults).to_string(), r#"class="btn""#);
    }
}
