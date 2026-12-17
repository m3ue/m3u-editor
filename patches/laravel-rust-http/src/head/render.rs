//! Writes a resolved head as HTML, and filters the head elements that SSR rendered.

use std::collections::HashSet;

use super::element::{Element, Key};
use super::resolve::Resolved;
use super::schema::{SchemaEntry, SchemaProblem};
use crate::html::escape_into;

/// The URLs that links resolve against when a head renders.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Urls<'a> {
    /// The origin that [`url::to`](crate::url::to) uses, such as `https://example.com`.
    pub(crate) origin: &'a str,
    /// The current page, or `None` outside a request.
    pub(crate) page: Option<Page<'a>>,
}

impl Urls<'_> {
    pub(crate) fn resolve(&self, href: &str) -> String {
        laravel_core::http::url::join(self.origin, href)
    }
}

/// The current page's URL and query.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Page<'a> {
    /// The URL without its query.
    pub(crate) url: &'a str,
    /// The query, percent-encoded and without its `?`.
    pub(crate) query: &'a str,
}

impl Page<'_> {
    /// The URL with only the named query parameters, in the order named.
    pub(crate) fn url_keeping(&self, kept: &[String]) -> String {
        let pairs: Vec<_> = url::form_urlencoded::parse(self.query.as_bytes()).collect();
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for name in kept {
            for (_, value) in pairs.iter().filter(|(key, _)| key == name) {
                query.append_pair(name, value);
            }
        }
        let query = query.finish();

        if query.is_empty() {
            self.url.to_owned()
        } else {
            format!("{}?{query}", self.url)
        }
    }
}

/// One rendered tag and its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tag {
    key: Key,
    markup: Markup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Markup {
    Title(String),
    Meta {
        attribute: &'static str,
        name: String,
        content: String,
        media: Option<String>,
    },
    Link {
        rel: String,
        href: String,
        attributes: Vec<(String, Option<String>)>,
    },
    JsonLd(String),
}

/// Whether tags carry their `data-inertia` keys, which Inertia's client uses to update them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamp {
    Plain,
    Keyed,
}

impl Tag {
    pub(crate) fn meta(key: Key, attribute: &'static str, name: &str, content: &str, media: Option<String>) -> Self {
        Self {
            key,
            markup: Markup::Meta {
                attribute,
                name: name.to_owned(),
                content: content.to_owned(),
                media,
            },
        }
    }

    pub(crate) fn link(key: Key, rel: &str, href: &str, attributes: &[(String, Option<String>)]) -> Self {
        Self {
            key,
            markup: Markup::Link {
                rel: rel.to_owned(),
                href: href.to_owned(),
                attributes: attributes.to_vec(),
            },
        }
    }

    pub(crate) fn json_ld(key: Key, json: &str) -> Self {
        Self {
            key,
            markup: Markup::JsonLd(json.to_owned()),
        }
    }

    fn write(&self, out: &mut String, stamp: Stamp) {
        let open = |out: &mut String, element: &str| {
            out.push('<');
            out.push_str(element);
            if stamp == Stamp::Keyed {
                attribute(out, "data-inertia", self.key.as_str());
            }
        };

        match &self.markup {
            Markup::Title(title) => {
                open(out, "title");
                out.push('>');
                escape_into(title, out);
                out.push_str("</title>");
            }
            Markup::Meta {
                attribute: kind,
                name,
                content,
                media,
            } => {
                open(out, "meta");
                attribute(out, kind, name);
                attribute(out, "content", content);
                if let Some(media) = media {
                    attribute(out, "media", media);
                }
                out.push('>');
            }
            Markup::Link { rel, href, attributes } => {
                open(out, "link");
                attribute(out, "rel", rel);
                attribute(out, "href", href);
                for (name, value) in attributes {
                    match value {
                        Some(value) => attribute(out, name, value),
                        None => {
                            out.push(' ');
                            out.push_str(name);
                        }
                    }
                }
                out.push('>');
            }
            Markup::JsonLd(json) => {
                open(out, "script");
                attribute(out, "type", "application/ld+json");
                out.push('>');
                escape_script(json, out);
                out.push_str("</script>");
            }
        }
    }
}

fn attribute(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    escape_into(value, out);
    out.push('"');
}

/// Writes JSON with `<`, `>`, and `&` as Unicode escapes, so that a string such as `</script>`
/// can't end the element. These characters appear only inside JSON strings, where the escapes
/// have the same meaning.
fn escape_script(json: &str, out: &mut String) {
    for character in json.chars() {
        match character {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            character => out.push(character),
        }
    }
}

/// A resolved head's tags, in render order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Document {
    tags: Vec<Tag>,
}

impl Document {
    /// The tags without keys, one per line, for plain views.
    pub(crate) fn html(&self) -> String {
        self.write(Stamp::Plain).join("\n")
    }

    /// The tags with their `data-inertia` keys, one string each, for Inertia.
    #[cfg_attr(
        not(any(test, feature = "inertia")),
        expect(dead_code, reason = "only Inertia renders keyed tags")
    )]
    pub(crate) fn keyed(&self) -> Vec<String> {
        self.write(Stamp::Keyed)
    }

    fn write(&self, stamp: Stamp) -> Vec<String> {
        self.tags
            .iter()
            .map(|tag| {
                let mut out = String::new();
                tag.write(&mut out, stamp);
                out
            })
            .collect()
    }
}

/// The SSR head elements that the keyed tags don't cover. An element is kept when its
/// `data-inertia` key isn't among the tags' keys, and SSR's `<title>` is dropped when the tags
/// have one. The comparison uses keys instead of markup, because the client's `title` callback
/// rewrites the text of the SSR title.
#[cfg_attr(
    not(any(test, feature = "inertia")),
    expect(dead_code, reason = "only Inertia filters SSR elements")
)]
pub(crate) fn foreign<'a>(keyed: &[String], ssr: &'a [String]) -> impl Iterator<Item = &'a str> {
    let keys: HashSet<&str> = keyed.iter().filter_map(|tag| data_inertia_key(tag)).collect();
    let has_title = keyed.iter().any(|tag| is_title_element(tag));

    ssr.iter().map(String::as_str).filter(move |element| {
        let owned_key = data_inertia_key(element).is_some_and(|key| keys.contains(key));
        let owned_title = has_title && is_title_element(element);

        !owned_key && !owned_title
    })
}

/// The value of the `data-inertia` attribute in an element's opening tag.
fn data_inertia_key(element: &str) -> Option<&str> {
    let opening = &element[..element.find('>').unwrap_or(element.len())];
    let (_, rest) = opening.split_once(" data-inertia=\"")?;

    rest.split_once('"').map(|(key, _)| key)
}

fn is_title_element(element: &str) -> bool {
    let element = element.trim_start().as_bytes();

    element.len() > 6
        && element[..6].eq_ignore_ascii_case(b"<title")
        && (element[6] == b'>' || element[6].is_ascii_whitespace())
}

/// Renders a resolved head's tags: the title, then each element in family order, keeping
/// insertion order within a family. Invalid schemas render nothing and are returned as problems.
pub(crate) fn render(resolved: &Resolved, urls: &Urls<'_>) -> (Document, Vec<SchemaProblem>) {
    let mut tags = Vec::new();
    if !resolved.title.is_empty() {
        tags.push(Tag {
            key: Key::title(),
            markup: Markup::Title(resolved.title.clone()),
        });
    }
    let mut problems = Vec::new();

    let mut elements: Vec<_> = resolved.elements.values().collect();
    elements.sort_by_key(|element| element.family());
    for element in elements {
        match element {
            Element::Schema(SchemaEntry::Invalid(problem)) => problems.push(problem.clone()),
            element => element.tags(urls, &mut tags),
        }
    }

    (Document { tags }, problems)
}
