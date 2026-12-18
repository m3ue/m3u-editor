//! Assertions on a response's head.

use serde_json::Value;

use crate::html::{decode, start_tag};

/// The `<title>`, `<meta>`, `<link>`, and JSON-LD tags of a response's head, from
/// [`TestResponse::assert_head`](crate::testing::TestResponse::assert_head).
///
/// [`has`](Self::has) and [`missing`](Self::missing) find tags by key. A tag matches a key in
/// any of these cases:
///
/// - The tag's `data-inertia` key is the key.
/// - The tag is the `<title>` and the key is `title`.
/// - The tag is a `<meta>` whose `name` or `property` is the key.
/// - The tag is a `<link>` whose `rel` is the key.
///
/// So keys such as `robots`, `og:title`, and `canonical` work for both plain views and Inertia
/// pages.
#[derive(Debug)]
pub struct AssertableHead {
    tags: Vec<Tag>,
    markup: String,
}

#[derive(Debug)]
struct Tag {
    name: String,
    attributes: Vec<(String, String)>,
    text: String,
}

impl Tag {
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(attribute, _)| attribute == name)
            .map(|(_, value)| value.as_str())
    }

    fn meta_name(&self) -> Option<&str> {
        self.attribute("name").or_else(|| self.attribute("property"))
    }

    fn is(&self, key: &str) -> bool {
        let named = match self.name.as_str() {
            "title" => key == "title",
            "meta" => self.meta_name() == Some(key),
            "link" => self.attribute("rel") == Some(key),
            _ => false,
        };

        named || self.attribute("data-inertia") == Some(key)
    }
}

#[expect(
    clippy::return_self_not_must_use,
    reason = "an assertion often ends its statement, so its result goes unused"
)]
impl AssertableHead {
    /// Asserts that the head has exactly one `<title>`, with this text.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn title(self, expected: &str) -> Self {
        let titles: Vec<&str> = self.named("title").map(|tag| tag.text.as_str()).collect();
        assert!(
            titles == [expected],
            "expected the title `{expected}`, but the head has {}\n\n{}",
            match titles.as_slice() {
                [] => "none".to_owned(),
                [title] => format!("`{title}`"),
                titles => format!("{} titles", titles.len()),
            },
            self.markup
        );
        self
    }

    /// Asserts that the head has a `<meta>` tag with this `name` or `property` and this content.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn meta(self, name: &str, content: &str) -> Self {
        let found = self
            .named("meta")
            .filter(|tag| tag.meta_name() == Some(name))
            .any(|tag| tag.attribute("content") == Some(content));
        assert!(
            found,
            "expected the meta tag `{name}` with `{content}`\n\n{}",
            self.markup
        );
        self
    }

    /// Asserts that the head has a `<link>` tag with this `rel` and URL.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn link(self, rel: &str, href: &str) -> Self {
        let found = self
            .named("link")
            .any(|tag| tag.attribute("rel") == Some(rel) && tag.attribute("href") == Some(href));
        assert!(found, "expected the `{rel}` link to `{href}`\n\n{}", self.markup);
        self
    }

    /// Asserts that the head has a JSON-LD schema with this `@type`, such as `Product`.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn schema(self, schema_type: &str) -> Self {
        let found = self
            .named("script")
            .filter(|tag| tag.attribute("type") == Some("application/ld+json"))
            .any(|tag| serde_json::from_str::<Value>(&tag.text).is_ok_and(|json| json["@type"] == schema_type));
        assert!(found, "expected a `{schema_type}` schema\n\n{}", self.markup);
        self
    }

    /// Asserts that a tag matches the key. [`AssertableHead`] describes how keys match.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn has(self, key: &str) -> Self {
        assert!(
            self.tags.iter().any(|tag| tag.is(key)),
            "expected a head tag `{key}`\n\n{}",
            self.markup
        );
        self
    }

    /// Asserts that no tag matches the key. [`AssertableHead`] describes how keys match.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn missing(self, key: &str) -> Self {
        assert!(
            !self.tags.iter().any(|tag| tag.is(key)),
            "expected no head tag `{key}`\n\n{}",
            self.markup
        );
        self
    }

    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Tag> {
        self.tags.iter().filter(move |tag| tag.name == name)
    }
}

/// What Laravel's own crates do with an [`AssertableHead`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait AssertableHeadInternals {
    /// Reads the head of an HTML document, or a list of head elements such as an Inertia page's.
    fn from_markup(markup: &str) -> Self;
}

impl AssertableHeadInternals for AssertableHead {
    fn from_markup(markup: &str) -> Self {
        let markup = head_section(markup);
        let mut tags = Vec::new();

        let mut rest = markup;
        while let Some(start) = rest.find('<') {
            let (element, after) = start_tag(&rest[start + 1..]);
            rest = after;

            let text = if matches!(element.name.as_str(), "title" | "script") {
                let closing = format!("</{}", element.name);
                let end = after.to_ascii_lowercase().find(&closing).unwrap_or(after.len());
                rest = &after[end..];
                if element.name == "title" {
                    decode(&after[..end])
                } else {
                    after[..end].to_owned()
                }
            } else {
                String::new()
            };

            if matches!(element.name.as_str(), "title" | "meta" | "link" | "script") {
                tags.push(Tag {
                    name: element.name,
                    attributes: element.attributes,
                    text,
                });
            }
        }

        Self {
            tags,
            markup: markup.trim().to_owned(),
        }
    }
}

/// The contents of a document's `<head>` element. When the document has no `<head>` element,
/// the head is the markup before `<body>`, as HTML parsers read it.
fn head_section(markup: &str) -> &str {
    let lower = markup.to_ascii_lowercase();
    let Some(index) = opening_tag(&lower, "head") else {
        return &markup[..opening_tag(&lower, "body").unwrap_or(markup.len())];
    };

    let start = lower[index..].find('>').map_or(lower.len(), |end| index + end + 1);
    let end = lower[start..].find("</head").map_or(lower.len(), |end| start + end);

    &markup[start..end]
}

fn opening_tag(lower: &str, name: &str) -> Option<usize> {
    lower
        .match_indices(&format!("<{name}"))
        .map(|(index, _)| index)
        .find(|index| lower[index + name.len() + 1..].starts_with(|c: char| c == '>' || c.is_ascii_whitespace()))
}
