//! `laravel::head`, which the `laravel-rust` package documents.

mod config;
mod element;
mod render;
mod resolve;
pub mod schema;
mod testing;

use std::sync::{Mutex, PoisonError};

use indexmap::IndexMap;

pub use self::config::{HeadConfig, HeadConfigInternals};
use self::element::{Element, Key};
pub use self::element::{
    Feed, Icon, ImagePreview, ImageType, Link, Media, Meta, OgAudio, OgImage, OgType, OgVideo, Preload, Robots,
    TwitterCard, TwitterImage,
};
use self::render::{Document, Page, Urls};
pub(crate) use self::resolve::RequestHead;
use self::schema::{Schema, SchemaEntry};
pub use self::testing::{AssertableHead, AssertableHeadInternals};
use crate::context::{Context, Internals};
use crate::error::Result;
use crate::http::html::Html;

pub use laravel_core::http::Paginated;

/// Metadata for a page's `<head>`, for any layer: the defaults, a route group, a route, a
/// handler, or an error page.
///
/// Every method takes the head by value and returns it. A head is plain data, so two heads never
/// share state:
///
/// ```
/// use laravel::head::{Head, Robots};
///
/// let head = Head::new()
///     .title("About")
///     .description("Who we are.")
///     .canonical()
///     .robots([Robots::Index, Robots::Follow]);
/// ```
///
/// Each tag has one entry. [`description`](Self::description) and `meta("description", ..)` write
/// the same entry, so the later call wins and only one tag renders.
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct Head {
    title: Option<Title>,
    title_template: Option<TitleTemplate>,
    elements: IndexMap<Key, Element>,
}

#[derive(Debug, Clone)]
enum Title {
    /// Rendered through the title template, unless it's in the defaults.
    Page(String),
    /// Rendered as written.
    Exact(String),
}

/// A title template, split at its one `%s`.
#[derive(Debug, Clone)]
struct TitleTemplate {
    before: String,
    after: String,
}

impl TitleTemplate {
    fn render(&self, title: &str) -> String {
        format!("{}{title}{}", self.before, self.after)
    }
}

impl Head {
    /// An empty head.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the `<title>`. Unless the title is in the defaults, it renders through the
    /// [title template](Self::title_template), such as `About · Laravel`.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(Title::Page(title.into()));
        self
    }

    /// Sets the `<title>` exactly as written, without the title template.
    pub fn exact_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(Title::Exact(title.into()));
        self
    }

    /// Sets the template that titles render through. The defaults' own title and exact titles
    /// skip the template. `%s` stands for the page's title, and the highest layer's template
    /// wins. Without a template, a title renders as `%s · {app name}`, such as `About · Laravel`.
    /// A template of `%s` renders titles as written:
    ///
    /// ```
    /// use laravel::head::Head;
    ///
    /// let defaults = Head::new().title_template("%s | Laravel News");
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the template doesn't contain `%s` exactly once.
    #[track_caller]
    pub fn title_template(mut self, template: impl Into<String>) -> Self {
        let template = template.into();
        let mut parts = template.split("%s");
        let (Some(before), Some(after), None) = (parts.next(), parts.next(), parts.next()) else {
            panic!("the title template `{template}` must contain `%s` exactly once");
        };

        self.title_template = Some(TitleTemplate {
            before: before.to_owned(),
            after: after.to_owned(),
        });
        self
    }

    /// Sets `<meta name="description">`. Open Graph and Twitter descriptions fall back to it.
    pub fn description(self, description: impl Into<String>) -> Self {
        self.meta("description", description)
    }

    /// Adds a canonical link to the current page's URL, without its query string. The URL starts
    /// with the request's origin, as [`url::to`](crate::url::to) URLs do. Outside a request, no
    /// link renders.
    ///
    /// Error pages leave out the canonical link unless the error metadata from
    /// [`HeadConfig::errors`] or [`HeadConfig::error`] sets one.
    pub fn canonical(self) -> Self {
        self.link(Link::current_page("canonical", Vec::new()))
    }

    /// Adds a canonical link to the current page's URL that keeps only the listed query
    /// parameters, in the order listed. Listed parameters that the request doesn't have are left
    /// out, and when none remain, the URL has no `?`. Otherwise, it works like
    /// [`canonical`](Self::canonical).
    ///
    /// On `/blog?utm_source=news&page=2`, this links to `https://example.com/blog?page=2`:
    ///
    /// ```
    /// use laravel::head::Head;
    ///
    /// let head = Head::new().canonical_with_query(["page"]);
    /// ```
    pub fn canonical_with_query(self, kept: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let kept = kept.into_iter().map(|name| name.as_ref().to_owned()).collect();

        self.link(Link::current_page("canonical", kept))
    }

    /// Adds a canonical link to `url`. A path, such as `/about`, resolves against the request's
    /// origin, as [`url::to`](crate::url::to) does. Error pages leave this link out, as they do
    /// for [`canonical`](Self::canonical).
    pub fn canonical_url(self, url: impl Into<String>) -> Self {
        self.link(Link::new("canonical", url))
    }

    /// Sets `<meta name="robots">` from one directive or several, such as `robots(Robots::None)`
    /// or `robots([Robots::NoIndex, Robots::Follow])`.
    pub fn robots(self, robots: impl IntoIterator<Item = Robots>) -> Self {
        let directives: Vec<String> = robots.into_iter().map(Robots::directive).collect();
        self.meta("robots", directives.join(", "))
    }

    /// Asks search engines not to index the page or follow its links, with `noindex, nofollow`.
    pub fn hidden_from_robots(self) -> Self {
        self.robots([Robots::NoIndex, Robots::NoFollow])
    }

    /// Sets `og:type`.
    pub fn og_type(self, kind: OgType) -> Self {
        self.meta("og:type", kind.into_content())
    }

    /// Sets `og:title`. Without it, Open Graph uses the page's title.
    pub fn og_title(self, title: impl Into<String>) -> Self {
        self.meta("og:title", title)
    }

    /// Sets `og:description`. Without it, Open Graph uses the page's description.
    pub fn og_description(self, description: impl Into<String>) -> Self {
        self.meta("og:description", description)
    }

    /// Sets `og:site_name`.
    pub fn og_site_name(self, name: impl Into<String>) -> Self {
        self.meta("og:site_name", name)
    }

    /// Sets `og:locale`, such as `en_US`.
    pub fn og_locale(self, locale: impl Into<String>) -> Self {
        self.meta("og:locale", locale)
    }

    /// Adds an Open Graph image, keyed by its URL as written. A page's images replace the
    /// defaults' images.
    ///
    /// Crawlers need absolute URLs, so a path, such as `/hero.jpg`, resolves against the request's
    /// origin when the head renders, as [`url::to`](crate::url::to) does. Outside a request, the
    /// path resolves against `app.url`. The image's secure URL, videos, audio files, and
    /// [`twitter_image`](Self::twitter_image) resolve the same way.
    pub fn og_image(self, image: impl Into<OgImage>) -> Self {
        self.put(Element::OgMedia(image.into().0))
    }

    /// Adds an Open Graph video, keyed by its URL as written. A page's videos replace the
    /// defaults' videos. A path resolves against the request's origin, as it does for
    /// [`og_image`](Self::og_image).
    pub fn og_video(self, video: impl Into<OgVideo>) -> Self {
        self.put(Element::OgMedia(video.into().0))
    }

    /// Adds an Open Graph audio file, keyed by its URL as written. A page's audio files replace
    /// the defaults' audio files. A path resolves against the request's origin, as it does for
    /// [`og_image`](Self::og_image).
    pub fn og_audio(self, audio: impl Into<OgAudio>) -> Self {
        self.put(Element::OgMedia(audio.into().0))
    }

    /// Sets `twitter:card`. Once a head has any Twitter tag, such as this one, missing Twitter
    /// tags fall back to the Open Graph and document tags.
    pub fn twitter_card(self, card: TwitterCard) -> Self {
        self.meta("twitter:card", card.as_str())
    }

    /// Sets `twitter:site` to the site's handle, such as `@laravelphp`.
    pub fn twitter_site(self, handle: impl Into<String>) -> Self {
        self.meta("twitter:site", handle)
    }

    /// Sets `twitter:creator` to the author's handle.
    pub fn twitter_creator(self, handle: impl Into<String>) -> Self {
        self.meta("twitter:creator", handle)
    }

    /// Sets `twitter:title`. Without it, Twitter uses `og:title`, and then the page's title.
    pub fn twitter_title(self, title: impl Into<String>) -> Self {
        self.meta("twitter:title", title)
    }

    /// Sets `twitter:description`. Without it, Twitter uses `og:description`, and then the page's
    /// description.
    pub fn twitter_description(self, description: impl Into<String>) -> Self {
        self.meta("twitter:description", description)
    }

    /// Sets `twitter:image`. Without it, Twitter uses the first Open Graph image and its alt text.
    /// A path resolves against the request's origin, as it does for [`og_image`](Self::og_image).
    pub fn twitter_image(self, image: impl Into<TwitterImage>) -> Self {
        self.put(Element::TwitterImage(image.into()))
    }

    /// Sets `<meta name="theme-color">`.
    pub fn theme_color(self, color: impl Into<String>) -> Self {
        self.meta("theme-color", color)
    }

    /// Sets `<meta name="theme-color">` for a media query, such as [`Media::Dark`].
    pub fn theme_color_for(self, media: impl Into<Media>, color: impl Into<String>) -> Self {
        self.meta_tag(Meta::name("theme-color", color).media(media))
    }

    /// Sets `<meta name="application-name">`.
    pub fn application_name(self, name: impl Into<String>) -> Self {
        self.meta("application-name", name)
    }

    /// Sets `<meta name="color-scheme">`, such as `light dark`.
    pub fn color_scheme(self, scheme: impl Into<String>) -> Self {
        self.meta("color-scheme", scheme)
    }

    /// Adds `<meta name="mobile-web-app-capable" content="yes">`, so that a page saved to the home
    /// screen opens without the browser's interface.
    pub fn web_app_capable(self) -> Self {
        self.meta("mobile-web-app-capable", "yes")
    }

    /// Adds an icon, keyed by its URL.
    pub fn icon(self, icon: impl Into<Icon>) -> Self {
        self.link(icon.into().link("icon"))
    }

    /// Adds an Apple touch icon, keyed by its URL.
    pub fn apple_touch_icon(self, icon: impl Into<Icon>) -> Self {
        self.link(icon.into().link("apple-touch-icon"))
    }

    /// Sets the URL of the web app manifest.
    pub fn manifest(self, href: impl Into<String>) -> Self {
        self.link(Link::new("manifest", href))
    }

    /// Preloads a resource that the page needs soon. A font preload also gets `crossorigin`.
    pub fn preload(self, href: impl Into<String>, destination: Preload) -> Self {
        self.link(destination.link(href.into()))
    }

    /// Prefetches a resource that a later page may need.
    pub fn prefetch(self, href: impl Into<String>) -> Self {
        self.link(Link::new("prefetch", href))
    }

    /// Connects to an origin early, such as a font host.
    pub fn preconnect(self, href: impl Into<String>) -> Self {
        self.link(Link::new("preconnect", href))
    }

    /// Resolves an origin's DNS early.
    pub fn dns_prefetch(self, href: impl Into<String>) -> Self {
        self.link(Link::new("dns-prefetch", href))
    }

    /// Links to the previous page of a paginated series. Pair it with
    /// [`canonical_with_query`](Self::canonical_with_query) so that each page has its own
    /// canonical URL.
    pub fn prev_page(self, href: impl Into<String>) -> Self {
        self.link(Link::new("prev", href))
    }

    /// Links to the next page of a paginated series.
    pub fn next_page(self, href: impl Into<String>) -> Self {
        self.link(Link::new("next", href))
    }

    /// Sets pagination metadata from a paginator: a canonical URL preserving the paginator's query
    /// parameter (such as `page` or `cursor`) along with `<link rel="prev">` and
    /// `<link rel="next">` links when present.
    ///
    /// ```no_run
    /// use laravel::head::{self, Head};
    /// use laravel::pagination::Paginator;
    ///
    /// fn attach(products: &Paginator<String>) {
    ///     head::merge(Head::new().paginated(products));
    /// }
    /// ```
    pub fn paginated(self, paginator: &impl Paginated) -> Self {
        let mut head = self.canonical_with_query([paginator.page_param()]);
        if let Some(prev) = paginator.previous_page_url() {
            head = head.prev_page(prev);
        }
        if let Some(next) = paginator.next_page_url() {
            head = head.next_page(next);
        }
        head
    }

    /// Links to the page in another language, keyed by its locale, such as
    /// `alternate("fr", "https://example.com/fr")`.
    pub fn alternate(self, locale: impl Into<String>, href: impl Into<String>) -> Self {
        self.link(Link::new("alternate", href).attr("hreflang", locale))
    }

    /// Adds an RSS or Atom feed, keyed by its URL.
    pub fn feed(self, feed: Feed) -> Self {
        self.link(feed.link())
    }

    /// Adds a `<meta>` tag, keyed by its name. Open Graph names, such as `og:locale:alternate` and
    /// `article:author`, render with `property`, and other names render with `name`. A name that
    /// has its own method writes the same entry as that method, so `meta("og:image", url)` is
    /// the same as `og_image(url)`.
    ///
    /// ```
    /// use laravel::head::Head;
    ///
    /// let head = Head::new().meta("format-detection", "telephone=no");
    /// ```
    pub fn meta(self, name: impl Into<String>, content: impl Into<String>) -> Self {
        self.meta_tag(Meta::auto(name, content))
    }

    /// Adds a `<meta>` tag with an attribute or media query of your choosing.
    ///
    /// ```
    /// use laravel::head::{Head, Media, Meta};
    ///
    /// let head = Head::new().meta_tag(Meta::name("theme-color", "#111827").media(Media::Dark));
    /// ```
    pub fn meta_tag(self, meta: Meta) -> Self {
        self.put(Element::from_meta(meta))
    }

    /// Adds a `<link>` tag. A link shares its key with the method that writes the same link, so a
    /// `canonical` link replaces the one from [`canonical`](Self::canonical).
    pub fn link(self, link: Link) -> Self {
        self.put(Element::Link(link))
    }

    /// Adds JSON-LD structured data, keyed by its content. The schema serializes when you add it,
    /// and any problem with it is reported when the head renders. The
    /// [`head::schema`](crate::head::schema) module describes the built-in types.
    pub fn schema(self, schema: impl Schema) -> Self {
        self.put(Element::Schema(SchemaEntry::new(&schema)))
    }

    fn put(mut self, element: Element) -> Self {
        self.elements.insert(element.key(), element);
        self
    }

    /// Lays a higher layer over this one. The higher layer's values win for each single value and
    /// each key, and each key keeps the position where it first appeared.
    pub(crate) fn overlay(mut self, higher: Self) -> Self {
        self.title = higher.title.or(self.title);
        self.title_template = higher.title_template.or(self.title_template);
        self.elements.extend(higher.elements);
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.title.is_none() && self.title_template.is_none() && self.elements.is_empty()
    }
}

/// Merges metadata into the current request's head. Later calls win, so a handler can override
/// what middleware merged. Error metadata takes precedence over both.
///
/// ```no_run
/// use laravel::head::{self, Head};
///
/// pub async fn about() -> &'static str {
///     head::merge(Head::new().title("About").description("Who we are."));
///
///     "About"
/// }
/// ```
///
/// Call `merge` before the response renders. Views and Inertia pages render when the handler
/// returns.
///
/// `merge` takes anything that converts into a [`Head`], so a model can describe its own page:
///
/// ```no_run
/// use laravel::head::{self, Head};
///
/// struct Post {
///     title: String,
///     excerpt: String,
/// }
///
/// impl From<&Post> for Head {
///     fn from(post: &Post) -> Self {
///         Head::new().title(&post.title).description(&post.excerpt)
///     }
/// }
///
/// pub async fn show() -> &'static str {
///     let post = Post {
///         title: "Hello World".to_owned(),
///         excerpt: "The first post.".to_owned(),
///     };
///     head::merge(&post);
///
///     "Hello World"
/// }
/// ```
///
/// # Panics
///
/// Panics outside of the application, or when the application isn't handling a request, such as
/// in a queued job.
#[track_caller]
pub fn merge(head: impl Into<Head>) {
    let context = Context::expect("laravel::head::merge()");
    // The conversion is application code, so it runs before the head's lock is taken...
    let head = head.into();

    let merged = change(&context, |request| {
        let runtime = std::mem::take(&mut request.runtime);
        request.runtime = runtime.overlay(head);
    });
    assert!(
        merged,
        "`laravel::head::merge()` can only be used while the application handles a request"
    );
}

/// Renders the current head as HTML tags, for a template engine of your own. MiniJinja views
/// call it as `{{ head() }}`. Outside of a request, it renders the defaults without a canonical
/// link.
///
/// # Errors
///
/// Fails in debug mode when a JSON-LD schema is invalid. Outside debug mode, `render` logs a
/// warning and leaves the schema out.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn render() -> Result<Html> {
    let context = Context::expect("laravel::head::render()");

    Ok(Html::raw(document(&context)?.html()))
}

/// The current head's tags with their `data-inertia` keys, as Inertia's `head` prop carries them.
#[cfg(feature = "inertia")]
pub(crate) fn keyed(context: &Context) -> Result<Vec<String>> {
    Ok(document(context)?.keyed())
}

/// An Inertia root view's head: the keyed tags, followed by the SSR elements that the keyed tags
/// don't cover.
#[cfg(feature = "inertia")]
pub(crate) fn inertia_head(keyed: &[String], ssr: &[String]) -> String {
    let elements: Vec<&str> = keyed
        .iter()
        .map(String::as_str)
        .chain(render::foreign(keyed, ssr))
        .collect();

    elements.join("\n")
}

/// Changes the head of the request that `context` belongs to. Returns `false` when `context`
/// doesn't belong to a request.
pub(crate) fn change(context: &Context, change: impl FnOnce(&mut RequestHead)) -> bool {
    let Some(request) = context.request() else {
        return false;
    };

    let head = request.local::<Mutex<RequestHead>>();
    change(&mut head.lock().unwrap_or_else(PoisonError::into_inner));
    true
}

fn document(context: &Context) -> Result<Document> {
    let request = context.request();
    let head = request
        .map(|request| request.local::<Mutex<RequestHead>>())
        .map(|head| head.lock().unwrap_or_else(PoisonError::into_inner).clone())
        .unwrap_or_default();
    let page = request.map(|request| {
        (
            laravel_core::http::url::join(request.origin(), request.path()),
            request.query(),
        )
    });
    let urls = Urls {
        origin: context.origin(),
        page: page.as_ref().map(|(url, query)| Page { url, query }),
    };
    let config = context.config();

    let resolved = resolve::resolve(context.part::<HeadConfig>(), &config.app.name, head);
    let (document, problems) = render::render(&resolved, &urls);

    for problem in problems {
        if config.app.debug {
            return Err(problem.into());
        }
        tracing::warn!(%problem, "a JSON-LD schema was left out of the head");
    }

    Ok(document)
}

#[cfg(test)]
mod tests;
