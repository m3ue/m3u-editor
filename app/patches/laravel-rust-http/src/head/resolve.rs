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
    fill_fallbacks(&mut resolved);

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

/// Fills each absent target from its first present source, in table order, so that a target such
/// as `og:title` is filled before `twitter:title` reads it.
const FALLBACKS: [Fallback; 5] = [
    Fallback {
        target: "og:title",
        gate: Gate::OpenGraph,
        sources: &[Source::Title],
    },
    Fallback {
        target: "og:description",
        gate: Gate::OpenGraph,
        sources: &[Source::Meta("description")],
    },
    Fallback {
        target: "twitter:title",
        gate: Gate::Twitter,
        sources: &[Source::Meta("og:title"), Source::Title],
    },
    Fallback {
        target: "twitter:description",
        gate: Gate::Twitter,
        sources: &[Source::Meta("og:description"), Source::Meta("description")],
    },
    Fallback {
        target: "twitter:image",
        gate: Gate::Twitter,
        sources: &[Source::FirstOgImage],
    },
];

struct Fallback {
    target: &'static str,
    gate: Gate,
    sources: &'static [Source],
}

/// Which tags must be present for a fallback to apply, so that a head without Open Graph or
/// Twitter tags doesn't gain them.
#[derive(Clone, Copy)]
enum Gate {
    OpenGraph,
    Twitter,
}

enum Source {
    Title,
    Meta(&'static str),
    FirstOgImage,
}

impl Source {
    fn element(&self, target: &str, resolved: &Resolved) -> Option<Element> {
        let mut elements = resolved.elements.values();

        match self {
            Self::Title => Some(Element::from_meta(Meta::auto(target, &resolved.title))),
            Self::Meta(name) => elements
                .find_map(|element| element.meta_content(name))
                .map(|content| Element::from_meta(Meta::auto(target, content))),
            Self::FirstOgImage => elements.find_map(Element::og_image).map(Element::TwitterImage),
        }
    }
}

fn fill_fallbacks(resolved: &mut Resolved) {
    let open_graph = resolved
        .elements
        .values()
        .any(|element| element.family().is_open_graph());
    let twitter = resolved
        .elements
        .values()
        .any(|element| element.family() == Family::Twitter);

    for fallback in &FALLBACKS {
        let applies = match fallback.gate {
            Gate::OpenGraph => open_graph,
            Gate::Twitter => twitter,
        };
        if !applies {
            continue;
        }

        let filled = fallback
            .sources
            .iter()
            .find_map(|source| source.element(fallback.target, resolved));
        if let Some(element) = filled {
            resolved.elements.entry(element.key()).or_insert(element);
        }
    }
}
