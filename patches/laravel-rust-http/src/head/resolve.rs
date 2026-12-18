//! Combines a request's head layers with the defaults, and fills in the fallbacks.

use std::collections::HashSet;
use std::sync::Arc;

use http::StatusCode;
use indexmap::IndexMap;

use super::element::{Element, Family, Key, Meta};
use super::{Head, HeadConfig, Title};

/// A request's head layers. Each layer has one writer: routing sets `route`,
/// [`merge`](super::merge) writes `runtime`, and the error handler sets `status`.
/// [`resolve`] combines the layers when the head renders.
#[derive(Debug, Clone, Default)]
pub(crate) struct RequestHead {
    pub(crate) route: Option<Arc<Head>>,
    pub(crate) runtime: Head,
    pub(crate) status: Option<StatusCode>,
}

/// A head with its layers combined and its title rendered through its template, ready to render.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    pub(super) title: String,
    pub(super) elements: IndexMap<Key, Element>,
}

/// Combines the layers, lowest first: the application's name as the title, the defaults, the
/// route, and the runtime layer. For an error, the status reason as the title, `errors`, and
/// `error(status)` follow. An error page has no canonical URL, so only a canonical link from the
/// error layer remains.
pub(crate) fn resolve(config: &HeadConfig, app_name: &str, request: RequestHead) -> Resolved {
    let mut page = request
        .route
        .map(Arc::unwrap_or_clone)
        .unwrap_or_default()
        .overlay(request.runtime);
    let error = request.status.map(|status| config.error_layer(status));
    let drops_canonical = error.as_ref().is_some_and(|error| {
        !error
            .elements
            .values()
            .any(|element| element.family() == Family::Canonical)
    });
    if let Some(error) = error {
        page = page.overlay(error);
    }

    let mut resolved = combine(&config.defaults, app_name, page);
    if drops_canonical {
        resolved
            .elements
            .retain(|_, element| element.family() != Family::Canonical);
    }
    resolved.fill_fallbacks();

    resolved
}

/// Lays the page over the defaults. Only this boundary has rules of its own: the defaults' title
/// renders as written, and a page's media replace the defaults' media of the same family.
fn combine(defaults: &Head, app_name: &str, page: Head) -> Resolved {
    let Head {
        title,
        title_template,
        elements: page_elements,
    } = page;

    let title = match title {
        Some(Title::Page(text)) => match title_template.as_ref().or(defaults.title_template.as_ref()) {
            Some(template) => template.render(&text),
            None => format!("{text} · {app_name}"),
        },
        Some(Title::Exact(text)) => text,
        None => match &defaults.title {
            Some(Title::Page(text) | Title::Exact(text)) => text.clone(),
            None => app_name.to_owned(),
        },
    };

    let replaced: HashSet<Family> = page_elements
        .values()
        .map(Element::family)
        .filter(|family| family.replaces_defaults())
        .collect();
    let mut elements: IndexMap<Key, Element> = defaults
        .elements
        .iter()
        .filter(|(_, element)| !replaced.contains(&element.family()))
        .map(|(key, element)| (key.clone(), element.clone()))
        .collect();
    elements.extend(page_elements);

    Resolved { title, elements }
}

impl Resolved {
    // Only fill families already present, with Open Graph first so Twitter can inherit its values...
    fn fill_fallbacks(&mut self) {
        if self.elements.values().any(|element| element.family().is_open_graph()) {
            self.fallback(Element::Meta(Meta::property("og:title", &self.title)));
            if let Some(description) = self.meta("description") {
                self.fallback(Element::Meta(Meta::property("og:description", description)));
            }
        }

        if self
            .elements
            .values()
            .any(|element| element.family() == Family::Twitter)
        {
            let title = self.meta("og:title").unwrap_or(&self.title);
            self.fallback(Element::Meta(Meta::name("twitter:title", title)));
            if let Some(description) = self.meta("og:description").or_else(|| self.meta("description")) {
                self.fallback(Element::Meta(Meta::name("twitter:description", description)));
            }
            if let Some(image) = self.elements.values().find_map(Element::og_image) {
                self.fallback(Element::TwitterImage(image));
            }
        }
    }

    fn meta(&self, name: &str) -> Option<&str> {
        self.elements.values().find_map(|element| element.meta_content(name))
    }

    fn fallback(&mut self, element: Element) {
        self.elements.entry(element.key()).or_insert(element);
    }
}
