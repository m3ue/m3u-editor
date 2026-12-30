//! `laravel::view`, which the `laravel-rust` package documents.

pub(crate) mod attributes;
mod config;
mod engine;
mod finder;
#[cfg(feature = "minijinja")]
mod jinja;
#[doc(hidden)]
pub mod reload;
mod routes;

use std::borrow::Cow;
use std::panic::Location;
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(feature = "minijinja")]
pub use minijinja;
use serde::Serialize;
use serde_json::{Map, Value};

pub use self::attributes::{AttributeValue, Attributes};
pub(crate) use self::config::Views;
pub use self::config::{ViewConfig, ViewConfigInternals};
#[doc(hidden)]
pub use self::engine::Format;
pub use self::engine::{DataLayers, Engine, Template, TemplateError};
pub use self::finder::{ViewError, ViewFile, ViewFinder, ViewSource};
#[cfg(feature = "minijinja")]
pub use self::jinja::MiniJinja;
use crate::config::Config;
use crate::context::{Context, Internals};
use crate::error::ErrorInternals as _;
use crate::error::Result;
pub use crate::http::html::Html;
use crate::http::response_headers::PendingHeaders;
use crate::http::{IntoResponse, Response};
use crate::session::{Session, SessionInternals as _};

/// A view to render with some data, returned from a handler or rendered with
/// [`View::render`].
///
/// The data is any `Serialize` value that serializes to a map, such as a struct or the data that
/// [`data!`] builds. Pass `()` for no data:
///
/// ```no_run
/// use laravel::view::{View, view};
///
/// async fn about() -> View {
///     view("about", ())
/// }
/// ```
///
/// # View names
///
/// A name uses dots for directories, without an extension: `users.index` is
/// `resources/views/users/index.html`, or the file with another engine's extension. Templates
/// refer to each other the same way, as in `{% extends "layouts.app" %}`. A package's views are
/// named with their namespace, as in `billing::invoice`.
///
/// The view isn't looked up until it renders, so a missing view fails at render time, not when
/// `view` is called.
#[track_caller]
pub fn view(name: impl Into<String>, data: impl IntoViewData) -> View {
    View {
        name: name.into(),
        data: data.into_view_data(),
        markup: Vec::new(),
        #[cfg(feature = "minijinja")]
        values: Vec::new(),
        old_input: None,
        block: None,
        status: None,
        headers: PendingHeaders::default(),
        location: Location::caller(),
    }
}

/// Whether a view with this name exists, in the application's views or a package's.
///
/// # Panics
///
/// Panics outside of the application.
#[must_use]
#[track_caller]
pub fn exists(name: &str) -> bool {
    Context::expect("laravel::view::exists()")
        .part::<Views>()
        .finder
        .find(name)
        .is_ok()
}

/// A view to render with some data, created by [`view`]. It renders when it is sent as a
/// response or when you call [`render`](View::render).
///
/// As a response, it is `200 OK` with `text/html`. When it fails to render, the response is the
/// error page instead.
#[must_use = "a view does nothing unless it's returned or rendered"]
#[derive(Debug, Clone)]
pub struct View {
    name: String,
    pub(crate) data: ViewData,
    markup: Vec<(String, Html)>,
    #[cfg(feature = "minijinja")]
    values: Vec<(String, minijinja::Value)>,
    old_input: Option<Map<String, Value>>,
    block: Option<String>,
    status: Option<http::StatusCode>,
    headers: PendingHeaders,
    location: &'static Location<'static>,
}

impl View {
    crate::http::response_headers::header_methods!(headers);

    /// Respond with another status, such as `422` or `StatusCode::UNPROCESSABLE_ENTITY`.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    pub fn with_status(mut self, status: impl crate::http::IntoStatusCode) -> Self {
        self.status = Some(status.into_status_code());
        self
    }

    pub(crate) fn set_old_input(&mut self, input: Map<String, Value>) {
        self.old_input = Some(input);
    }

    /// Gives the view markup to display without escaping, such as HTML rendered from trusted
    /// Markdown. The markup replaces any data with the same name.
    ///
    /// ```no_run
    /// # use laravel::view::{Html, View, data, view};
    /// # fn render_markdown(_: &str) -> Html { Html::raw("") }
    /// async fn show() -> View {
    ///     let body = render_markdown("# Hello");
    ///
    ///     view("posts.show", data! { title => "Hello" }).with_html("body", body)
    /// }
    /// ```
    pub fn with_html(mut self, name: impl Into<String>, markup: Html) -> Self {
        let name = name.into();
        #[cfg(feature = "minijinja")]
        self.values.retain(|(existing, _)| *existing != name);
        self.markup.retain(|(existing, _)| *existing != name);
        self.markup.push((name, markup));
        self
    }

    /// Gives a `MiniJinja` template a value as it is, without serializing it to JSON, such as an
    /// object whose methods the template calls. The value replaces any data or markup with the
    /// same name, and layouts and includes see it too.
    ///
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use laravel::view::minijinja::value::{Object, Value};
    /// # use laravel::view::{View, view};
    /// #[derive(Debug)]
    /// struct Entry {
    ///     slug: String,
    /// }
    ///
    /// impl Object for Entry {
    ///     fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
    ///         match key.as_str()? {
    ///             "url" => Some(Value::from(format!("/blog/{}", self.slug))),
    ///             _ => None,
    ///         }
    ///     }
    /// }
    ///
    /// async fn show() -> View {
    ///     let entry = Entry { slug: "hello".into() };
    ///
    ///     view("entries.show", ()).with_value("entry", Value::from_object(entry))
    /// }
    /// ```
    ///
    /// Only the `MiniJinja` engine reads these values. They aren't part of the view's
    /// [`data`](Self::data), so test assertions on view data don't see them.
    #[cfg(feature = "minijinja")]
    pub fn with_value(mut self, name: impl Into<String>, value: minijinja::Value) -> Self {
        let name = name.into();
        self.markup.retain(|(existing, _)| *existing != name);
        self.values.retain(|(existing, _)| *existing != name);
        self.values.push((name, value));
        self
    }

    /// Renders only the `{% block %}` named `block`, rather than the whole page, such as to
    /// replace part of a page from a JavaScript request.
    ///
    /// ```no_run
    /// # use laravel::view::{View, data, view};
    /// async fn search(partial: bool) -> View {
    ///     let results = vec!["Taylor"];
    ///     let page = view("users.index", data! { results });
    ///
    ///     if partial { page.fragment("results") } else { page }
    /// }
    /// ```
    pub fn fragment(mut self, block: impl Into<String>) -> Self {
        self.block = Some(block.into());
        self
    }

    /// Renders only one block when `condition` is true, as in
    /// `view(..).fragment_if(partial, "results")`.
    pub fn fragment_if(self, condition: bool, block: impl Into<String>) -> Self {
        if condition { self.fragment(block) } else { self }
    }

    /// The view's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The view's own data, without the data shared with every view.
    #[must_use]
    pub const fn data(&self) -> &ViewData {
        &self.data
    }

    /// Renders the view to HTML, with the shared data and the session's form errors.
    ///
    /// # Errors
    ///
    /// Fails with a `500` when the view can't be found, its data can't be serialized or isn't a
    /// map, or its engine fails to render it.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, such as in a plain unit test.
    #[track_caller]
    pub fn render(&self) -> Result<Html> {
        let context = Context::expect("laravel::view()");
        let session = Session::of(&context);
        let shared = shared(&context);

        // Point every failure at the `view()` call that made the view, not at the framework...
        request_data(&shared, session.as_ref())
            .and_then(|request| self.render_with(&context, Format::Html, &request, session.as_ref()))
            .map_err(|error| error.at(self.location))
    }

    fn render_with(
        &self,
        context: &Context,
        format: Format,
        request: &Map<String, Value>,
        session: Option<&Session>,
    ) -> Result<Html> {
        let views = context.part::<Views>();
        let data = self.data.values()?;
        let (file, engine) = views.find(&self.name)?;

        let started = std::time::Instant::now();
        let html = engine.render(&Template {
            name: &self.name,
            file: &file,
            shared: &views.shared,
            request,
            data,
            markup: &self.markup,
            #[cfg(feature = "minijinja")]
            values: &self.values,
            old_input: self.old_input.as_ref(),
            block: self.block.as_deref(),
            format,
            finder: &views.finder,
            session,
            config: context.config(),
            #[cfg(feature = "minijinja")]
            minijinja: &views.minijinja,
        })?;
        tracing::debug!(
            target: "laravel::view",
            view = %self.name,
            duration_ms = crate::foundation::telemetry::duration_ms(started.elapsed()),
            "View rendered",
        );

        Ok(html)
    }
}

/// What Laravel's own crates do with a [`View`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait ViewInternals {
    /// Renders the view for an email, without the current request's shared data, session, and
    /// form errors.
    ///
    /// # Errors
    ///
    /// Fails as [`View::render`] does.
    fn render_for_mail(&self, format: Format) -> Result<Html>;
}

impl ViewInternals for View {
    #[track_caller]
    fn render_for_mail(&self, format: Format) -> Result<Html> {
        let context = Context::expect("laravel::view()");

        self.render_with(&context, format, &Map::new(), None)
            .map_err(|error| error.at(self.location))
    }
}

/// The data shared with the request's views. It includes the form errors that the session
/// flashed, unless the view was given errors of its own.
fn request_data<'a>(shared: &'a ViewData, session: Option<&Session>) -> Result<Cow<'a, Map<String, Value>>> {
    let mut request = Cow::Borrowed(shared.values()?);

    if !request.contains_key("form_errors")
        && let Some(forms) = session.and_then(|session| session.get::<Value>("errors"))
    {
        let request = request.to_mut();
        if !request.contains_key("errors")
            && let Some(errors) = forms.get("default")
        {
            request.insert("errors".to_owned(), errors.clone());
        }
        request.insert("form_errors".to_owned(), forms);
    }

    Ok(request)
}

/// Renders the view, or the error that kept the view from rendering. The view's name and data
/// stay on the response for [`assert_view_is`](crate::testing::TestResponse::assert_view_is) in
/// tests.
impl IntoResponse for View {
    fn into_response(self) -> Response {
        let mut response = match self.render() {
            Ok(html) => {
                let response = self.headers.finish(html.into_response());
                match self.status {
                    Some(status) => response.with_status(status),
                    None => response,
                }
            }
            Err(error) => error.into_response(),
        };
        response.extensions_mut().insert(RenderedView {
            name: self.name,
            data: Arc::new(self.data),
            fragment: self.block,
        });
        response
    }
}

#[derive(Debug, Clone)]
pub struct RenderedView {
    pub name: String,
    pub data: Arc<ViewData>,
    pub fragment: Option<String>,
}

/// A view's data: a map of names to values, each serialized to JSON when it is added. Rendering
/// the view reports any value that couldn't be serialized.
///
/// Build it with [`data!`], or from any `Serialize` value that serializes to a map, such as a
/// struct.
#[derive(Debug, Clone, Default)]
pub struct ViewData {
    values: Map<String, Value>,
    error: Option<Arc<str>>,
}

impl ViewData {
    /// Creates empty view data.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a value under a name, replacing any value with the same name.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Serialize) {
        self.insert_serialized(name.into(), serde_json::to_value(value));
    }

    pub(crate) fn insert_serialized(&mut self, name: String, value: serde_json::Result<Value>) {
        match value {
            Ok(value) => {
                self.values.insert(name, value);
            }
            Err(error) => {
                self.error
                    .get_or_insert_with(|| format!("the view data `{name}` can't be serialized: {error}").into());
            }
        }
    }

    /// The serialized value under `name`, or `None` when there's no value or the value failed to
    /// serialize.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// The names and values, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.values.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Whether the data is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn values(&self) -> Result<&Map<String, Value>> {
        self.error
            .as_ref()
            .map_or_else(|| Ok(&self.values), |error| Err(crate::error::fail(&**error)))
    }
}

/// View data can nest, as in `data! { orders => [data! { total => 5 }] }`. A value that couldn't
/// be serialized fails the serialization.
impl Serialize for ViewData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.error.as_ref().map_or_else(
            || self.values.serialize(serializer),
            |error| Err(serde::ser::Error::custom(error)),
        )
    }
}

/// Conversion into a view's [`ViewData`], for [`view`]'s data argument.
///
/// Every `Serialize` type implements it. A value that doesn't serialize to a map, such as a
/// number, fails when the view renders.
pub trait IntoViewData {
    /// Converts the value into view data.
    fn into_view_data(self) -> ViewData;
}

impl<T: Serialize> IntoViewData for T {
    fn into_view_data(self) -> ViewData {
        match serde_json::to_value(self) {
            Ok(Value::Object(values)) => ViewData { values, error: None },
            Ok(Value::Null) => ViewData::new(),
            Ok(other) => ViewData {
                values: Map::new(),
                error: Some(format!("a view's data must be a struct or a map, not `{other}`").into()),
            },
            Err(error) => {
                let error = error.to_string();
                let error = if error.starts_with("the view data `") {
                    error
                } else {
                    format!("the view's data can't be serialized: {error}")
                };
                ViewData {
                    values: Map::new(),
                    error: Some(error.into()),
                }
            }
        }
    }
}

/// Builds a view's [`ViewData`] from the variables it names, from `name => value` pairs, or from
/// `"name" => value` pairs for names that aren't identifiers.
///
/// ```
/// use laravel::view::data;
///
/// let users = vec!["Taylor"];
/// let data = data! { users, title => "Users", "page-title" => "All users" };
///
/// assert_eq!(data.get("title").unwrap(), "Users");
/// assert_eq!(data.get("page-title").unwrap(), "All users");
/// ```
///
/// Rendering the view reports a value that can't be serialized, such as a map whose keys aren't
/// strings.
#[macro_export]
#[doc(hidden)]
macro_rules! __view_data {
    (@insert $data:ident;) => {};
    (@insert $data:ident; $name:ident => $value:expr $(, $($rest:tt)*)?) => {
        $data.insert($crate::view::__private::name(::std::stringify!($name)), &$value);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    (@insert $data:ident; $name:literal => $value:expr $(, $($rest:tt)*)?) => {
        $data.insert($name, &$value);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    (@insert $data:ident; $name:ident $(, $($rest:tt)*)?) => {
        $data.insert($crate::view::__private::name(::std::stringify!($name)), &$name);
        $crate::__view_data!(@insert $data; $($($rest)*)?);
    };
    () => {
        $crate::view::ViewData::new()
    };
    ($($tokens:tt)*) => {{
        let mut data = $crate::view::ViewData::new();
        $crate::__view_data!(@insert data; $($tokens)*);
        data
    }};
}

#[doc(inline)]
pub use crate::__view_data as data;

#[doc(hidden)]
pub mod __private {
    /// A name from an identifier, without the `r#` of a raw one.
    #[must_use]
    pub fn name(identifier: &str) -> &str {
        identifier.strip_prefix("r#").unwrap_or(identifier)
    }
}

/// Shares a value with every view rendered for the current request, such as the signed-in user
/// from a middleware. A view's own data takes precedence when names match.
///
/// To share a value with every view of every request, use [`ViewConfig::share`]. Rendering a
/// view reports any shared value that can't be serialized.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn share(name: &str, value: impl Serialize) {
    let context = Context::expect("laravel::view::share()");
    // Serialize before locking because serialization may share data itself...
    let value = serde_json::to_value(value);

    let shared = context.local::<Shared>();
    let mut data = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::make_mut(&mut data).insert_serialized(name.to_owned(), value);
}

/// The data a context shares with every view it renders.
#[derive(Default)]
struct Shared(Mutex<Arc<ViewData>>);

fn shared(context: &Context) -> Arc<ViewData> {
    Arc::clone(
        &context
            .local::<Shared>()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    )
}

/// The Content Security Policy nonce for the current request, if any.
#[derive(Default)]
struct CspNonce(Mutex<Option<String>>);

/// Sets a Content Security Policy nonce for the current request.
///
/// Every tag that [`vite`] and [`vite_react_refresh`] render for this request includes `nonce="..."`,
/// and templates can read the same value with `{{ csp_nonce() }}` for inline `<script>` or
/// `<style>` tags. Passing an empty string clears the nonce.
///
/// ```no_run
/// use laravel::http::{Next, Request, Response, middleware};
/// use laravel::view;
///
/// #[middleware]
/// pub async fn csp_headers(request: Request, next: Next) -> Response {
///     let nonce = laravel::str::random(32);
///
///     view::use_csp_nonce(&nonce);
///
///     let response = next.run(request).await;
///
///     response.with_header(
///         "content-security-policy",
///         format!("script-src 'nonce-{nonce}' 'strict-dynamic'; style-src 'nonce-{nonce}'"),
///     )
/// }
/// ```
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn use_csp_nonce(nonce: impl Into<String>) {
    let context = Context::expect("laravel::view::use_csp_nonce()");
    let nonce = nonce.into();
    let stored = context.local::<CspNonce>();
    *stored.0.lock().unwrap_or_else(PoisonError::into_inner) = (!nonce.is_empty()).then_some(nonce);
}

/// Returns the Content Security Policy nonce set for the current request with [`use_csp_nonce`],
/// or `None` when no nonce was set.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
#[must_use]
pub fn csp_nonce() -> Option<String> {
    let context = Context::expect("laravel::view::csp_nonce()");
    nonce_in(&context)
}

/// The nonce set for the current request, or `None` outside the application, such as when an error
/// page is rendered after the request's task ended.
pub(crate) fn current_csp_nonce() -> Option<String> {
    Context::current().and_then(|context| nonce_in(&context))
}

fn nonce_in(context: &Context) -> Option<String> {
    context
        .local::<CspNonce>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Returns the `<script>` and `<link>` tags for Vite entry points, such as
/// `vite(["resources/js/app.ts"])`. In templates, the helper is `vite(..)`.
///
/// The tags load assets from the dev server while `npm run dev` is running, and otherwise from
/// the manifest that `npm run build` writes. Every tag carries any nonce set with
/// [`use_csp_nonce`] and any Subresource Integrity hash recorded in the build manifest.
///
/// While the dev server runs in debug mode, the page also reloads once the application restarts
/// with new code. Before reloading, it dispatches a cancelable `laravel:restarted` event on the
/// `document`, so a page can refresh its data its own way instead.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn vite<I, S>(entries: I) -> Html
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let context = Context::expect("laravel::view::vite()");
    let nonce = nonce_in(&context);
    let assets = assets_for(&context, nonce.as_deref());

    let mut tags = assets.tags(entries);
    if context.config().app.debug && assets.is_running_hot() {
        tags.push_str(&reload::script(nonce.as_deref()));
    }

    Html::raw(tags)
}

/// Returns React Fast Refresh's preamble, which a React app needs before its asset tags while
/// Vite's dev server runs. Otherwise, it returns empty markup. In templates, the helper is
/// `vite_react_refresh()`.
///
/// The preamble carries any nonce set with [`use_csp_nonce`].
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn vite_react_refresh() -> Html {
    let context = Context::expect("laravel::view::vite_react_refresh()");
    let nonce = nonce_in(&context);
    Html::raw(assets_for(&context, nonce.as_deref()).react_refresh())
}

/// Converts a value into a JavaScript expression that is safe in a `<script>` and in any
/// attribute with either quote style, such as Alpine's `x-data`. In templates, the `js` filter
/// does the same.
///
/// ```
/// # fn main() -> laravel::Result<()> {
/// let data = laravel::view::js(["Taylor", "<b>"])?;
///
/// assert_eq!(data.as_str(), r#"JSON.parse(`[\u0022Taylor\u0022,\u0022\u003Cb\u003E\u0022]`)"#);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails with a `500` when the value can't be serialized as JSON.
pub fn js(value: impl Serialize) -> Result<Html> {
    let json = serde_json::to_string(&value)?;

    // Template literals work in quoted attributes and scripts, where HTML entities are not decoded...
    let mut script = String::with_capacity(json.len() + 16);
    script.push_str("JSON.parse(`");
    for character in json.chars() {
        match character {
            '\\' => script.push_str("\\\\"),
            '"' => script.push_str("\\u0022"),
            '\'' => script.push_str("\\u0027"),
            '`' => script.push_str("\\u0060"),
            '$' => script.push_str("\\u0024"),
            '<' => script.push_str("\\u003C"),
            '>' => script.push_str("\\u003E"),
            '&' => script.push_str("\\u0026"),
            '\u{2028}' => script.push_str("\\u2028"),
            '\u{2029}' => script.push_str("\\u2029"),
            _ => script.push(character),
        }
    }
    script.push_str("`)");

    Ok(Html::raw(script))
}

pub(crate) fn assets(config: &Config) -> ::vite::Vite {
    ::vite::Vite::with_public_dir(config.app.public_path(""))
        .asset_url(config.app.asset_url.as_deref().unwrap_or_default())
        .watch(config.app.debug)
}

fn assets_for(context: &Context, nonce: Option<&str>) -> ::vite::Vite {
    let vite = assets(context.config());
    match nonce {
        Some(nonce) => vite.csp_nonce(nonce),
        None => vite,
    }
}

/// Converts a view into event data, which renders the view when the event is sent.
impl From<View> for crate::http::sse::EventData {
    fn from(view: View) -> Self {
        Self::rendered(view)
    }
}

impl crate::http::sse::Render for View {
    fn render(&self) -> Result<String> {
        Ok(View::render(self)?.into_string())
    }
}
