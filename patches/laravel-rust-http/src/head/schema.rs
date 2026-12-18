//! JSON-LD structured data, added to a head with [`Head::schema`](super::Head::schema).
//!
//! The built-in types cover common schema.org types. [`Thing`] builds any other type one property
//! at a time, and any `Serialize` struct that implements [`Schema`] becomes a type of its own:
//!
//! ```
//! use laravel::head::Head;
//! use laravel::head::schema::{Availability, Offer, Product, Schema, Thing};
//!
//! #[derive(serde::Serialize)]
//! #[serde(rename_all = "camelCase")]
//! struct JobPosting {
//!     title: String,
//! }
//!
//! impl Schema for JobPosting {
//!     fn schema_type(&self) -> &str {
//!         "JobPosting"
//!     }
//! }
//!
//! let head = Head::new()
//!     .schema(Product::new().name("Shoes").offers(Offer::new().price(49.99).currency("USD").availability(Availability::InStock)))
//!     .schema(Thing::new("Recipe").set("name", "Pancakes"))
//!     .schema(JobPosting { title: "Rust developer".into() });
//! ```
//!
//! A schema with an empty `@type`, or with a null or empty value at any depth, is invalid. In debug
//! mode, rendering the head fails with the schema's type and the path of the bad value. Otherwise,
//! the head logs a warning and leaves the schema out.

use std::fmt;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::time::Timestamp;

/// A JSON-LD value with a schema.org type. Implement `Schema` for a `Serialize` struct to add a
/// type of your own. The head adds `@context` and `@type` to the struct's properties.
///
/// Nested structs don't get an `@type` of their own. Use [`Thing`] or a built-in type for a nested
/// value that needs one.
pub trait Schema: Serialize {
    /// The schema.org type, such as `JobPosting`.
    fn schema_type(&self) -> &str;
}

impl<T: Schema + ?Sized> Schema for &T {
    fn schema_type(&self) -> &str {
        (**self).schema_type()
    }
}

/// Any schema.org type, built one property at a time:
///
/// ```
/// use laravel::head::schema::Thing;
///
/// let recipe = Thing::new("Recipe").set("name", "Pancakes").set("recipeYield", 4);
/// ```
///
/// A `Thing` serializes with its `@type`, so it keeps its type when it's nested in another schema.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub struct Thing {
    kind: String,
    properties: Map<String, Value>,
}

impl Thing {
    /// Creates an empty value of the schema.org type `kind`.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            properties: Map::new(),
        }
    }

    /// Sets a property, replacing any earlier value.
    ///
    /// # Panics
    ///
    /// Panics when the value can't serialize to JSON, such as a map with keys that aren't strings.
    #[track_caller]
    pub fn set(self, property: &str, value: impl Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => self.insert(property, value),
            Err(error) => panic!("the schema property `{property}` can't serialize to JSON: {error}"),
        }
    }

    fn insert(mut self, property: &str, value: impl Into<Value>) -> Self {
        self.properties.insert(property.to_owned(), value.into());
        self
    }

    fn nest(self, property: &str, thing: Self) -> Self {
        let mut object = Map::with_capacity(thing.properties.len() + 1);
        object.insert("@type".to_owned(), Value::from(thing.kind));
        object.extend(thing.properties);

        self.insert(property, object)
    }
}

impl Serialize for Thing {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.properties.len() + 1))?;
        map.serialize_entry("@type", &self.kind)?;
        for (name, value) in &self.properties {
            map.serialize_entry(name, value)?;
        }

        map.end()
    }
}

impl Schema for Thing {
    fn schema_type(&self) -> &str {
        &self.kind
    }
}

macro_rules! built_in {
    ($(#[$doc:meta])* $name:ident, $kind:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq)]
        #[must_use]
        pub struct $name(Thing);

        impl $name {
            #[doc = concat!("An empty `", $kind, "`.")]
            pub fn new() -> Self {
                Self(Thing::new($kind))
            }

            /// Sets any other property, as [`Thing::set`] does.
            ///
            /// # Panics
            ///
            /// Panics when the value can't serialize to JSON.
            #[track_caller]
            pub fn set(self, property: &str, value: impl Serialize) -> Self {
                Self(self.0.set(property, value))
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.0.serialize(serializer)
            }
        }

        impl Schema for $name {
            fn schema_type(&self) -> &str {
                $kind
            }
        }
    };
}

macro_rules! text_properties {
    ($name:ident { $($method:ident => $property:literal),* $(,)? }) => {
        impl $name {
            $(
                #[doc = concat!("Sets `", $property, "`.")]
                pub fn $method(self, value: impl Into<String>) -> Self {
                    Self(self.0.insert($property, value.into()))
                }
            )*
        }
    };
}

built_in!(
    /// A news or blog article: `Article`.
    Article,
    "Article"
);
built_in!(
    /// A blog post: `BlogPosting`.
    BlogPosting,
    "BlogPosting"
);
built_in!(
    /// A product for sale: `Product`.
    Product,
    "Product"
);
built_in!(
    /// An offer to sell a product: `Offer`.
    Offer,
    "Offer"
);
built_in!(
    /// A product's brand: `Brand`.
    Brand,
    "Brand"
);
built_in!(
    /// A company or other organization: `Organization`.
    Organization,
    "Organization"
);
built_in!(
    /// A person: `Person`.
    Person,
    "Person"
);
built_in!(
    /// A web page: `WebPage`.
    WebPage,
    "WebPage"
);
built_in!(
    /// A website: `WebSite`.
    WebSite,
    "WebSite"
);

text_properties!(Article { headline => "headline", description => "description", image => "image", url => "url" });
text_properties!(BlogPosting { headline => "headline", description => "description", image => "image", url => "url" });
text_properties!(Product { name => "name", description => "description", image => "image", sku => "sku" });
text_properties!(Offer { currency => "priceCurrency", url => "url" });
text_properties!(Brand { name => "name", logo => "logo" });
text_properties!(Organization { name => "name", url => "url", logo => "logo" });
text_properties!(Person { name => "name", url => "url", image => "image" });
text_properties!(WebPage { name => "name", description => "description", url => "url" });
text_properties!(WebSite { name => "name", url => "url" });

macro_rules! authored {
    ($name:ident) => {
        impl $name {
            /// Sets `author`.
            pub fn author(self, author: Person) -> Self {
                Self(self.0.nest("author", author.0))
            }

            /// Sets `publisher`.
            pub fn publisher(self, publisher: Organization) -> Self {
                Self(self.0.nest("publisher", publisher.0))
            }

            /// Sets `datePublished`, in RFC 3339 format.
            pub fn date_published(self, date: impl Into<Timestamp>) -> Self {
                Self(self.0.insert("datePublished", date.into().to_string()))
            }

            /// Sets `dateModified`, in RFC 3339 format.
            pub fn date_modified(self, date: impl Into<Timestamp>) -> Self {
                Self(self.0.insert("dateModified", date.into().to_string()))
            }
        }
    };
}

authored!(Article);
authored!(BlogPosting);

macro_rules! same_as {
    ($name:ident) => {
        impl $name {
            /// Sets `sameAs` to the URLs of the same entity elsewhere, such as social profiles.
            pub fn same_as<U: Into<String>>(self, urls: impl IntoIterator<Item = U>) -> Self {
                let urls: Vec<Value> = urls.into_iter().map(|url| Value::from(url.into())).collect();
                Self(self.0.insert("sameAs", urls))
            }
        }
    };
}

same_as!(Organization);
same_as!(Person);

impl Product {
    /// Sets `brand`.
    pub fn brand(self, brand: Brand) -> Self {
        Self(self.0.nest("brand", brand.0))
    }

    /// Sets `offers`.
    pub fn offers(self, offer: Offer) -> Self {
        Self(self.0.nest("offers", offer.0))
    }
}

impl Offer {
    /// Sets `price`, as a number or a string such as `"19.99"`.
    pub fn price(self, price: impl Into<Value>) -> Self {
        Self(self.0.insert("price", price))
    }

    /// Sets `availability`.
    pub fn availability(self, availability: Availability) -> Self {
        Self(self.0.insert("availability", availability.url()))
    }
}

/// An offer's availability. It serializes as its schema.org URL, such as `https://schema.org/InStock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// `InStock`.
    InStock,
    /// `OutOfStock`.
    OutOfStock,
    /// `PreOrder`.
    PreOrder,
    /// `BackOrder`.
    BackOrder,
    /// `Discontinued`.
    Discontinued,
    /// `LimitedAvailability`.
    LimitedAvailability,
    /// `OnlineOnly`.
    OnlineOnly,
    /// `SoldOut`.
    SoldOut,
}

impl Availability {
    fn url(self) -> String {
        let name = match self {
            Self::InStock => "InStock",
            Self::OutOfStock => "OutOfStock",
            Self::PreOrder => "PreOrder",
            Self::BackOrder => "BackOrder",
            Self::Discontinued => "Discontinued",
            Self::LimitedAvailability => "LimitedAvailability",
            Self::OnlineOnly => "OnlineOnly",
            Self::SoldOut => "SoldOut",
        };

        format!("https://schema.org/{name}")
    }
}

impl Serialize for Availability {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.url())
    }
}

/// A breadcrumb trail, which serializes as `BreadcrumbList`. Items are numbered in the order you
/// add them.
///
/// ```
/// use laravel::head::schema::Breadcrumbs;
///
/// let trail = Breadcrumbs::new()
///     .item("Home", "https://example.com")
///     .item("Shop", "https://example.com/shop");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct Breadcrumbs {
    items: Vec<(String, String)>,
}

impl Breadcrumbs {
    /// Creates an empty trail.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a page to the end of the trail.
    pub fn item(mut self, name: impl Into<String>, url: impl Into<String>) -> Self {
        self.items.push((name.into(), url.into()));
        self
    }
}

impl Serialize for Breadcrumbs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let items: Vec<Value> = self
            .items
            .iter()
            .zip(1..)
            .map(|((name, url), position)| {
                json!({ "@type": "ListItem", "position": position, "name": name, "item": url })
            })
            .collect();

        json!({ "@type": "BreadcrumbList", "itemListElement": items }).serialize(serializer)
    }
}

impl Schema for Breadcrumbs {
    fn schema_type(&self) -> &str {
        "BreadcrumbList"
    }
}

/// Frequently asked questions and their answers, which serialize as `FAQPage`.
///
/// ```
/// use laravel::head::schema::Faq;
///
/// let faq = Faq::new().question("Is it free?", "Yes, it is open source.");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct Faq {
    questions: Vec<(String, String)>,
}

impl Faq {
    /// Creates an empty list of questions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a question and its answer.
    pub fn question(mut self, question: impl Into<String>, answer: impl Into<String>) -> Self {
        self.questions.push((question.into(), answer.into()));
        self
    }
}

impl Serialize for Faq {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let questions: Vec<Value> = self
            .questions
            .iter()
            .map(|(question, answer)| {
                json!({
                    "@type": "Question",
                    "name": question,
                    "acceptedAnswer": { "@type": "Answer", "text": answer },
                })
            })
            .collect();

        json!({ "@type": "FAQPage", "mainEntity": questions }).serialize(serializer)
    }
}

impl Schema for Faq {
    fn schema_type(&self) -> &str {
        "FAQPage"
    }
}

/// A schema that was serialized when it was added to a head, so that rendering runs no
/// application code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaEntry {
    /// The JSON-LD document.
    Valid(String),
    Invalid(SchemaProblem),
}

impl SchemaEntry {
    pub(crate) fn new(schema: &impl Schema) -> Self {
        let schema_type = schema.schema_type();
        let properties = match serde_json::to_value(schema) {
            Ok(Value::Object(properties)) => properties,
            Ok(_) => return Self::Invalid(SchemaProblem::new(schema_type, "doesn't serialize to a JSON object")),
            Err(error) => {
                return Self::Invalid(SchemaProblem::new(schema_type, &format!("can't serialize: {error}")));
            }
        };

        let mut document = Map::with_capacity(properties.len() + 2);
        document.insert("@context".to_owned(), Value::from("https://schema.org"));
        document.insert("@type".to_owned(), Value::from(schema_type));
        document.extend(
            properties
                .into_iter()
                .filter(|(name, _)| name != "@context" && name != "@type"),
        );
        let document = Value::Object(document);

        match validate(schema_type, &document) {
            Ok(()) => Self::Valid(document.to_string()),
            Err(problem) => Self::Invalid(problem),
        }
    }

    /// What makes this entry distinct from another, for its key.
    pub(crate) fn identity(&self) -> &str {
        match self {
            Self::Valid(json) => json,
            Self::Invalid(SchemaProblem(message)) => message,
        }
    }
}

/// Why a schema can't render.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct SchemaProblem(String);

impl SchemaProblem {
    fn new(schema_type: &str, problem: &str) -> Self {
        Self(format!("the `{schema_type}` schema {problem}"))
    }
}

fn validate(schema_type: &str, document: &Value) -> Result<(), SchemaProblem> {
    if schema_type.trim().is_empty() {
        return Err(SchemaProblem("a schema has an empty `@type`".to_owned()));
    }

    let mut path = Path(Vec::new());
    match find_empty(document, &mut path) {
        Some(emptiness) => Err(SchemaProblem::new(schema_type, &format!("has {emptiness} at `{path}`"))),
        None => Ok(()),
    }
}

/// The first null or empty value, depth first, leaving its path in `path`.
fn find_empty(value: &Value, path: &mut Path) -> Option<&'static str> {
    match value {
        Value::Null => Some("a null value"),
        Value::String(text) if text.is_empty() => Some("an empty string"),
        Value::Array(items) if items.is_empty() => Some("an empty array"),
        Value::Object(properties) if properties.is_empty() => Some("an empty object"),
        Value::Array(items) => items.iter().enumerate().find_map(|(index, item)| {
            path.0.push(Segment::Index(index));
            let found = find_empty(item, path);
            if found.is_none() {
                path.0.pop();
            }
            found
        }),
        Value::Object(properties) => properties.iter().find_map(|(name, property)| {
            path.0.push(Segment::Property(name.clone()));
            let found = find_empty(property, path);
            if found.is_none() {
                path.0.pop();
            }
            found
        }),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    }
}

struct Path(Vec<Segment>);

enum Segment {
    Property(String),
    Index(usize),
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (position, segment) in self.0.iter().enumerate() {
            match segment {
                Segment::Property(name) if position == 0 => f.write_str(name)?,
                Segment::Property(name) => write!(f, ".{name}")?,
                Segment::Index(index) => write!(f, "[{index}]")?,
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(schema: &impl Schema) -> String {
        match SchemaEntry::new(schema) {
            SchemaEntry::Invalid(problem) => problem.to_string(),
            SchemaEntry::Valid(json) => panic!("expected a problem, got {json}"),
        }
    }

    #[test]
    fn schemas_get_a_context_and_their_type_first() {
        let entry = SchemaEntry::new(
            &Product::new()
                .name("Shoes")
                .offers(Offer::new().price(49).currency("USD")),
        );

        assert_eq!(
            entry,
            SchemaEntry::Valid(
                r#"{"@context":"https://schema.org","@type":"Product","name":"Shoes","offers":{"@type":"Offer","price":49,"priceCurrency":"USD"}}"#
                    .to_owned()
            )
        );
    }

    #[test]
    fn breadcrumbs_and_questions_number_and_nest_themselves() {
        let trail = SchemaEntry::new(
            &Breadcrumbs::new()
                .item("Home", "https://a.test")
                .item("Shop", "https://a.test/shop"),
        );
        let faq = SchemaEntry::new(&Faq::new().question("Is it free?", "Yes."));

        assert_eq!(
            trail,
            SchemaEntry::Valid(
                concat!(
                    r#"{"@context":"https://schema.org","@type":"BreadcrumbList","itemListElement":["#,
                    r#"{"@type":"ListItem","position":1,"name":"Home","item":"https://a.test"},"#,
                    r#"{"@type":"ListItem","position":2,"name":"Shop","item":"https://a.test/shop"}]}"#,
                )
                .to_owned()
            )
        );
        assert_eq!(
            faq,
            SchemaEntry::Valid(
                concat!(
                    r#"{"@context":"https://schema.org","@type":"FAQPage","mainEntity":["#,
                    r#"{"@type":"Question","name":"Is it free?","acceptedAnswer":{"@type":"Answer","text":"Yes."}}]}"#,
                )
                .to_owned()
            )
        );
    }

    #[test]
    fn problems_name_the_type_and_the_path_of_the_bad_value() {
        let nested = Product::new()
            .name("Shoes")
            .offers(Offer::new().currency("USD").price(Value::Null));
        let in_a_list = Thing::new("Recipe").set("recipeIngredient", ["flour", ""]);

        assert_eq!(
            problem(&nested),
            "the `Product` schema has a null value at `offers.price`"
        );
        assert_eq!(
            problem(&in_a_list),
            "the `Recipe` schema has an empty string at `recipeIngredient[1]`"
        );
        assert_eq!(
            problem(&Thing::new("Event").set("location", Map::new())),
            "the `Event` schema has an empty object at `location`"
        );
        assert_eq!(
            problem(&Thing::new("Event").set("performers", Vec::<String>::new())),
            "the `Event` schema has an empty array at `performers`"
        );
        assert_eq!(problem(&Thing::new(" ")), "a schema has an empty `@type`");
    }
}
