//! `laravel::inertia`, which the `laravel-rust` package documents.

mod devtools;

pub use devtools::Recorder as DevToolsRecorder;

use std::any::{TypeId, type_name};
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::body::Body;
use axum::response::IntoResponse;
use http::request::Parts;

use ::inertia::PropError;
use ::inertia::axum::{InertiaLayer, MissingInertiaLayer};
use ::inertia::ssr::HttpGateway;
pub use ::inertia::testing::AssertablePage;
pub use ::inertia::{
    ChannelType, Config, HttpResponse, IntoProp, IntoProps, LiveChannel, LiveListener, Page as PageObject, Prop, Props,
    ProvidesScrollMetadata, ScrollMetadata, ValidationErrors, always, deep_merge, defer, lazy, live, merge, null, once,
    optional, props, scroll, scroll_with, try_lazy,
};

use crate::broadcast::{Broadcast, Channel, ChannelKind};
use crate::context::{Context, Internals};
use crate::error::{Error, ErrorInternals as _, Result};
use crate::errors::{ErrorPages, RenderRequest};
use crate::head::HeadConfigInternals as _;
use crate::http::{IntoMiddleware, MiddlewareGroup, Next, Request};
use crate::session::Flash;
use crate::view::{Html, View, ViewData};

/// Handles Inertia requests. Every method has a default, so you override only the methods you
/// need, such as [`share`](Self::share) to share props with every page.
///
/// Append the middleware to the `web` group with [`middleware`], as in
/// `web.append(inertia::middleware(HandleInertiaRequests))`.
pub trait Middleware: Send + Sync + 'static {
    /// Renders the root view, which is the HTML document that the page renders in on a first
    /// visit. By default, the root view is the view `app`, rendered with [`RootPage::view`].
    /// With the default engine, that view is `resources/views/app.html`.
    ///
    /// Override this method to render another view or HTML of your own.
    ///
    /// ```
    /// use laravel::inertia::{self, RootPage};
    /// use laravel::view::Html;
    ///
    /// struct HandleInertiaRequests;
    ///
    /// impl inertia::Middleware for HandleInertiaRequests {
    ///     fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
    ///         Ok(Html::raw(format!(
    ///             "<!DOCTYPE html><html><head>{}</head><body>{}</body></html>",
    ///             page.head(),
    ///             page.body()
    ///         )))
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with a `500` when the root view can't be rendered, as with any view.
    fn root_view(&self, page: &RootPage<'_>) -> Result<Html> {
        page.view("app").render()
    }

    /// The asset version. When a client has a different version, its next visit is a full page
    /// load. The default, `None`, uses a hash of Vite's build manifest.
    fn version(&self) -> Option<String> {
        None
    }

    /// Props shared with every page, such as the application's name or the signed-in user.
    ///
    /// This method runs on every request that passes through this middleware, before the
    /// handler and before any middleware that runs after this one. Wrap values that depend on
    /// the handler's work, or that are expensive to compute, in [`lazy`]. Lazy values are
    /// computed when a page renders.
    ///
    /// When a prop fails to resolve and [`error_page`](Self::error_page) is set, this method
    /// runs again, so that the error page has the shared props too. A shared prop that fails on
    /// the error page is left out of that page.
    ///
    /// ```
    /// use laravel::http::Request;
    /// use laravel::inertia::{self, Props, props};
    ///
    /// struct HandleInertiaRequests;
    ///
    /// impl inertia::Middleware for HandleInertiaRequests {
    ///     async fn share(&self, request: &Request) -> laravel::Result<Props> {
    ///         let session = request.session()?.clone();
    ///
    ///         Ok(props! {
    ///             status => session.get::<String>("status"),
    ///             cartCount => inertia::lazy(move || async move {
    ///                 session.get::<Vec<String>>("cart").unwrap_or_default().len()
    ///             }),
    ///         })
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// An error fails the request. The error renders the same way as errors outside Inertia,
    /// with the application's error views or the built-in page. It doesn't render with
    /// [`error_page`](Self::error_page), because that page would share the same failing props.
    fn share(&self, request: &Request) -> impl Future<Output = Result<Props>> + Send {
        let _ = request;
        async { Ok(Props::new()) }
    }

    /// Adjusts anything else about how pages render, such as encrypting the history of every
    /// page. Return the changed `config`. The default returns `config` unchanged.
    ///
    /// Render the root view with [`root_view`](Self::root_view) rather than
    /// [`Config::root_view`], because `root_view` replaces it. Only failures in `root_view`
    /// reach the application's error handling.
    fn configure(&self, config: Config) -> Config {
        config
    }

    /// The page component that renders errors, such as `Error`. The page receives an `error`
    /// prop that holds the error's `status` and `message`, along with the shared props. A shared
    /// prop that fails to resolve is left out of the error page, so treat shared props there as
    /// optional.
    ///
    /// The default, `None`, renders errors the same way as errors outside Inertia, with the
    /// application's error views or the built-in page. Requests that expect JSON still get
    /// JSON, and server errors in debug mode still get the debug page.
    fn error_page(&self) -> Option<&str> {
        None
    }
}

/// Adapts an Inertia [`Middleware`] into middleware for a group, as
/// [`layer`](crate::http::layer) adapts a tower layer:
///
/// ```
/// # use laravel::http::MiddlewareGroup;
/// # use laravel::inertia;
/// # struct HandleInertiaRequests;
/// # impl inertia::Middleware for HandleInertiaRequests {}
/// # fn configure(web: &mut MiddlewareGroup) {
/// web.append(inertia::middleware(HandleInertiaRequests));
/// # }
/// ```
///
/// The group still identifies the middleware by its own type, so
/// `web.remove::<HandleInertiaRequests>()` finds it, and `route:list` lists it as
/// `HandleInertiaRequests`.
pub const fn middleware<M: Middleware>(middleware: M) -> Adapter<M> {
    Adapter(middleware)
}

/// A page render, returned from a handler by [`render`] or [`Inertia::render`].
///
/// The page resolves its props and becomes JSON for Inertia visits or the root view's HTML
/// document for first visits. On a route without Inertia's middleware, returning the page fails
/// the request with a `500`.
///
/// ```no_run
/// use laravel::inertia::{self, Page, props};
///
/// pub async fn show() -> Page {
///     inertia::render("Users/Show", props! { name => "Taylor" })
///         .flash("toast", "Welcome back!")
/// }
/// ```
#[must_use = "a page render does nothing unless it is returned"]
pub struct Page {
    response: Result<::inertia::Response>,
    status: Option<http::StatusCode>,
}

impl Page {
    fn new(response: Result<::inertia::Response>) -> Self {
        Self { response, status: None }
    }

    fn map(mut self, f: impl FnOnce(::inertia::Response) -> ::inertia::Response) -> Self {
        self.response = self.response.map(f);
        self
    }

    /// Respond with another status, such as `429` or `StatusCode::TOO_MANY_REQUESTS`.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    pub fn with_status(mut self, status: impl crate::http::IntoStatusCode) -> Self {
        self.status = Some(status.into_status_code());
        self
    }

    /// Add a prop.
    pub fn with(self, key: impl Into<String>, value: impl IntoProp) -> Self {
        self.map(|response| response.with(key, value))
    }

    /// Add data for the root view only, which the page doesn't receive.
    pub fn with_view_data(self, key: impl Into<String>, value: impl serde::Serialize) -> Self {
        self.map(|response| response.with_view_data(key, value))
    }

    /// Flash data to this page.
    pub fn flash(self, key: impl Into<String>, value: impl serde::Serialize) -> Self {
        self.map(|response| response.flash(key, value))
    }

    /// Send a header with the page, whether it's sent as JSON or as a whole document. It replaces
    /// any header of the same name.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    pub fn with_header<K, V>(self, name: K, value: V) -> Self
    where
        K: TryInto<http::HeaderName>,
        K::Error: fmt::Debug,
        V: TryInto<http::HeaderValue>,
        V::Error: fmt::Debug,
    {
        self.map(|response| response.with_header(name, value))
    }

    /// Send several headers with the page.
    ///
    /// # Panics
    ///
    /// Panics when a name or value isn't a valid header.
    #[track_caller]
    pub fn with_headers<K, V>(self, headers: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: TryInto<http::HeaderName>,
        K::Error: fmt::Debug,
        V: TryInto<http::HeaderValue>,
        V::Error: fmt::Debug,
    {
        self.map(|response| response.with_headers(headers))
    }

    /// Encrypt this page in the browser history.
    pub fn encrypt_history(self, encrypt: bool) -> Self {
        self.map(|response| response.encrypt_history(encrypt))
    }

    /// Clear the browser history when this page is visited.
    pub fn clear_history(self) -> Self {
        self.map(::inertia::Response::clear_history)
    }

    /// Send integers outside JavaScript's safe range as `BigInt`s.
    pub fn preserve_big_integers(self, preserve: bool) -> Self {
        self.map(|response| response.preserve_big_integers(preserve))
    }

    /// Render this page on the client, even when SSR is enabled.
    pub fn without_ssr(self) -> Self {
        self.map(::inertia::Response::without_ssr)
    }
}

impl fmt::Debug for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Page").finish_non_exhaustive()
    }
}

impl crate::http::IntoResponse for Page {
    fn into_response(self) -> crate::http::Response {
        match self.response {
            Ok(response) => {
                let response = crate::http::IntoResponse::into_response(response);
                match self.status {
                    Some(status) => response.with_status(status),
                    None => response,
                }
            }
            Err(error) => crate::http::IntoResponse::into_response(error),
        }
    }
}

/// The current request's Inertia handle, available as a handler extractor or from
/// [`Request::inertia`].
///
/// Clones share state, so props shared or data flashed through one clone apply to the page
/// rendered through another.
#[derive(Clone, Debug)]
pub struct Inertia(::inertia::Inertia);

impl Inertia {
    /// The Inertia configuration for this request.
    #[must_use]
    pub fn config(&self) -> &Config {
        self.0.config()
    }

    /// Render a page component.
    ///
    /// `props` may be [`Props`], usually built with [`props!`], any `Serialize` type that
    /// serializes to an object (such as a struct), or `()` when the page needs no props beyond
    /// your shared data.
    pub fn render(&self, component: impl Into<String>, props: impl IntoProps) -> Page {
        Page::new(Ok(self.0.render(component, props)))
    }

    /// Share a prop with this request's page.
    pub fn share(&self, key: impl Into<String>, value: impl IntoProp) -> &Self {
        self.0.share(key, value);
        self
    }

    /// Flash data to the next page, in its `flash` field. Unlike props, flash data isn't kept in
    /// the browser history, which suits notifications.
    pub fn flash(&self, key: impl Into<String>, value: impl serde::Serialize) -> &Self {
        self.0.flash(key, value);
        self
    }

    /// Share validation errors with the next page, in the default error bag.
    pub fn with_errors(&self, errors: impl Into<ValidationErrors>) -> &Self {
        self.0.with_errors(errors);
        self
    }

    /// Share validation errors with the next page, in the given error bag.
    pub fn with_errors_in(&self, bag: impl Into<String>, errors: impl Into<ValidationErrors>) -> &Self {
        self.0.with_errors_in(bag, errors);
        self
    }

    /// Clear the browser history on the next page, so encrypted pages can't be restored.
    pub fn clear_history(&self) -> &Self {
        self.0.clear_history();
        self
    }

    /// Keep the URL fragment of the current visit across the next redirect.
    pub fn preserve_fragment(&self) -> &Self {
        self.0.preserve_fragment();
        self
    }

    /// Encrypt this request's page in the browser history.
    pub fn encrypt_history(&self, encrypt: bool) -> &Self {
        self.0.encrypt_history(encrypt);
        self
    }

    /// Redirect back to the previous page, the same page as
    /// [`Redirect::back`](crate::http::Redirect::back).
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[must_use = "a redirect does nothing unless it's returned"]
    #[track_caller]
    pub fn back(&self) -> HttpResponse {
        ::inertia::redirect(&crate::session::previous_url(&Context::expect("Inertia::back()")))
    }

    /// Share validation errors with the next page and redirect back.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[must_use = "a redirect does nothing unless it's returned"]
    #[track_caller]
    pub fn back_with_errors(&self, errors: impl Into<ValidationErrors>) -> HttpResponse {
        self.0.with_errors(errors);
        self.back()
    }

    /// Redirect to an external URL, or force a full page load. Inertia visits receive a
    /// `409 Conflict` with an `X-Inertia-Location` header.
    #[must_use = "a redirect does nothing unless it's returned"]
    pub fn location(&self, url: impl AsRef<str>) -> HttpResponse {
        self.0.location(url)
    }
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Inertia {
    type Rejection = MissingInertiaLayer;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> std::result::Result<Self, Self::Rejection> {
        <::inertia::Inertia as axum::extract::FromRequestParts<S>>::from_request_parts(parts, state)
            .await
            .map(Self)
    }
}

impl<S: Send + Sync> axum::extract::OptionalFromRequestParts<S> for Inertia {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> std::result::Result<Option<Self>, Self::Rejection> {
        <::inertia::Inertia as axum::extract::OptionalFromRequestParts<S>>::from_request_parts(parts, state)
            .await
            .map(|inertia| inertia.map(Self))
    }
}

/// Renders a page component with its props as the current request's page. Return the [`Page`]
/// from a handler:
///
/// ```no_run
/// use laravel::inertia::{self, Page, props};
///
/// pub async fn show() -> Page {
///     inertia::render("Users/Show", props! { name => "Taylor" })
/// }
/// ```
///
/// `props` may be [`Props`], any `Serialize` type that serializes to an object (such as a struct),
/// or `()` when the page needs no props beyond your shared data.
///
/// On a route without Inertia's middleware, such as a route in the `api` group, returning the
/// page fails the request with a `500`.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn render(component: impl Into<String>, props: impl IntoProps) -> Page {
    Page::new(current("laravel::inertia::render()").map(|inertia| inertia.render(component, props)))
}

/// Shares a prop with the current request's page.
///
/// ```no_run
/// use laravel::inertia::{self, Page};
///
/// pub async fn show() -> laravel::Result<Page> {
///     inertia::share("section", "billing")?;
///
///     Ok(inertia::render("Billing/Index", ()))
/// }
/// ```
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn share(key: impl Into<String>, value: impl IntoProp) -> Result<()> {
    current("laravel::inertia::share()")?.share(key, value);
    Ok(())
}

/// Flashes data to the next page. The data goes in the page's `flash` field rather than its
/// props, so the browser's history doesn't keep it. Use it for notifications:
///
/// ```no_run
/// use laravel::http::Redirect;
/// use laravel::inertia;
///
/// pub async fn store() -> laravel::Result<Redirect> {
///     inertia::flash("toast", "User created!")?;
///
///     Ok(Redirect::back())
/// }
/// ```
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does, or when the
/// value can't be serialized as JSON.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn flash(key: impl Into<String>, value: impl serde::Serialize) -> Result<()> {
    let inertia = current("laravel::inertia::flash()")?;
    let key = key.into();
    let value = serde_json::to_value(value)
        .map_err(|error| crate::error::fail(format!("the Inertia flash data `{key}` can't be serialized: {error}")))?;

    inertia.flash(key, value);
    Ok(())
}

/// Clears the browser history on the next page, so encrypted pages can't be restored.
///
/// ```no_run
/// use laravel::http::Redirect;
/// use laravel::inertia;
///
/// pub async fn destroy() -> laravel::Result<Redirect> {
///     inertia::clear_history()?;
///
///     Ok(Redirect::to("/login"))
/// }
/// ```
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn clear_history() -> Result<()> {
    current("laravel::inertia::clear_history()")?.clear_history();
    Ok(())
}

/// Encrypts the current request's page in the browser history.
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn encrypt_history(encrypt: bool) -> Result<()> {
    current("laravel::inertia::encrypt_history()")?.encrypt_history(encrypt);
    Ok(())
}

/// Keeps the URL fragment of the current visit across the next redirect.
///
/// ```no_run
/// use laravel::http::Redirect;
/// use laravel::inertia;
///
/// pub async fn update() -> laravel::Result<Redirect> {
///     inertia::preserve_fragment()?;
///
///     Ok(Redirect::back())
/// }
/// ```
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn preserve_fragment() -> Result<()> {
    current("laravel::inertia::preserve_fragment()")?.preserve_fragment();
    Ok(())
}

/// Returns a response that sends the browser to a URL with a full page load rather than an
/// Inertia visit, such as to an external payment page. Return the response from the handler.
///
/// # Errors
///
/// Fails with a `500` on routes without Inertia's middleware, as [`render`] does.
///
/// # Panics
///
/// Panics outside of the application.
#[track_caller]
pub fn location(url: impl AsRef<str>) -> Result<HttpResponse> {
    Ok(current("laravel::inertia::location()")?.location(url))
}

/// Returns the listeners for a broadcast event, for a [live](Prop::live) prop. There is one
/// listener on each of the event's channels, for the event's broadcast name. `on` doesn't
/// dispatch the event or call `broadcast_when`.
///
/// Props that listen for the same event refresh together, in one request. A live prop may also
/// be deferred, optional, once, or always. The page lists the prop's listeners even when the
/// response leaves the prop out, and the client refreshes an optional live prop only after the
/// page has loaded it.
///
/// ```no_run
/// use laravel::event::Event;
/// use laravel::inertia::{self, Page, props};
/// use laravel::routing::Params;
///
/// #[derive(Event)]
/// #[event(broadcast(private = "orders.{order_id}", name = "order.updated"))]
/// pub struct OrderUpdated {
///     pub order_id: u64,
/// }
///
/// pub async fn show(Params(order_id): Params<u64>) -> laravel::Result<Page> {
///     Ok(inertia::render(
///         "Orders/Show",
///         props! {
///             order => inertia::lazy(async move || order_id).live(inertia::on(&OrderUpdated { order_id })?),
///         },
///     ))
/// }
/// # fn web(route: &mut laravel::routing::Router) { route.get("/orders/{order}", show); }
/// ```
///
/// # Errors
///
/// Fails when the event's [`broadcast_on`](Broadcast::broadcast_on) fails, or when the event
/// broadcasts on no channels.
pub fn on<E: Broadcast>(event: &E) -> Result<Vec<LiveListener>> {
    let channels = event.broadcast_on()?;

    if channels.is_empty() {
        return Err(crate::error::fail(format!(
            "the `{}` event broadcasts on no channels, so a live prop can't listen for it: return its channels from `broadcast_on`, or name one with `inertia::on_channel`",
            type_name::<E>()
        )));
    }

    let name = event.broadcast_as();

    Ok(channels
        .into_iter()
        .map(|channel| LiveListener::new(channel.into(), [name]))
        .collect())
}

/// Returns the listener for a broadcast event on `channel`, for a [live](Prop::live) prop,
/// without needing an instance of the event.
///
/// The listener uses the event's derived name, which is the derive's `name` or else the struct
/// name. For an event that implements `broadcast_as` itself, use [`on`] instead.
///
/// ```
/// use laravel::broadcast::Channel;
/// use laravel::event::Event;
/// use laravel::inertia::{self, Props, props};
///
/// #[derive(Event)]
/// #[event(broadcast(private = "orders", name = "order.updated"))]
/// pub struct OrderUpdated;
///
/// fn props() -> laravel::Result<Props> {
///     Ok(props! {
///         metrics => inertia::defer(async || 42).live(inertia::on_channel::<OrderUpdated>(Channel::private("orders")?)),
///     })
/// }
/// ```
pub fn on_channel<E: Broadcast>(channel: Channel) -> Vec<LiveListener> {
    vec![LiveListener::new(channel.into(), [E::__NAME])]
}

impl From<Channel> for LiveChannel {
    fn from(channel: Channel) -> Self {
        match channel.kind() {
            ChannelKind::Public => Self::public(channel.name()),
            ChannelKind::Private => Self::private(channel.name()),
            ChannelKind::Presence => Self::presence(channel.name()),
        }
    }
}

/// The Inertia instance of the request a context belongs to, while Inertia's middleware runs.
#[derive(Default)]
struct Current(Mutex<Option<::inertia::Inertia>>);

fn bound(context: &Context) -> Option<::inertia::Inertia> {
    let current = context.request()?.local::<Current>();

    current.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn bind(context: &Context, inertia: Option<::inertia::Inertia>) {
    if let Some(request) = context.request() {
        let current = request.local::<Current>();
        *current.0.lock().unwrap_or_else(PoisonError::into_inner) = inertia;
    }
}

#[track_caller]
fn current(helper: &str) -> Result<::inertia::Inertia> {
    bound(&Context::expect(helper)).ok_or_else(|| {
        crate::error::fail(format!(
            "`{helper}` needs Inertia's middleware: use it in routes of the `web` group, which has it"
        ))
    })
}

/// An Inertia [`Middleware`] adapted into group middleware. Create one with [`middleware()`].
#[derive(Debug, Clone)]
pub struct Adapter<M>(M);

impl<M: Middleware> IntoMiddleware for Adapter<M> {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of(
            Handle(Arc::new(self.0)),
            [TypeId::of::<M>(), TypeId::of::<Self>()],
            type_name::<M>(),
        )
    }
}

struct Handle<M>(Arc<M>);

impl<M: Middleware> crate::http::Middleware for Handle<M> {
    async fn handle(&self, request: Request, next: Next) -> Result<crate::http::Response> {
        let middleware = &self.0;
        let failure = Arc::default();
        if let Some(capture) = request.extension::<devtools::Capture>() {
            capture.mark(&request);
        }

        let layer = InertiaLayer::new(middleware.configure(config(middleware, &failure, &request)))
            .session(|parts| parts.extensions.get::<crate::session::Session>().cloned());
        let shared = middleware.share(&request).await?;
        let error_page = middleware.error_page().map(str::to_owned);
        let session = request.extension::<crate::session::Session>().cloned();

        let handled = OnceLock::new();
        let mut flashed = None;

        let response = layer
            .handle_with(
                request.into_http(),
                async |mut request| {
                    let inertia = request
                        .extensions()
                        .get::<::inertia::Inertia>()
                        .cloned()
                        .expect("InertiaLayer installs Inertia before calling its handler");
                    if let Some(context) = Context::current() {
                        bind(&context, Some(inertia.clone()));
                        share_head(&inertia, &context, false);
                    }

                    for (key, prop) in shared {
                        inertia.share(key, prop);
                    }

                    if let Some(component) = error_page {
                        request.extensions_mut().insert(error_pages(inertia, component));
                    }

                    let mut response = next.run(Request::from_http(request)).await;
                    if let Some(RenderRequest(parts)) = response.extensions_mut().remove::<RenderRequest>() {
                        let _ = handled.set(parts);
                    }
                    // Inertia replaces some responses, such as a redirect to a fragment...
                    // so the session flashes the redirect's data from the response Inertia sends...
                    flashed = response.extensions_mut().remove::<Flash>();

                    Ok::<_, Infallible>(response.into_http())
                },
                |error| {
                    let type_name = error.type_name();
                    let error = Error::from_boxed(error.into_inner(), type_name);

                    render_prop_failure(&**middleware, error, handled.get())
                },
            )
            .await;
        if let Some(context) = Context::current() {
            bind(&context, None);
        }

        // Inertia's root view can't return an error, so defer failures to the normal error boundary...
        if let Some(error) = failure.lock().unwrap_or_else(PoisonError::into_inner).take() {
            return Err(error);
        }

        let mut response = crate::http::Response::from_http(response.unwrap_or_else(|never| match never {}));
        // A version reload renders no page, so keep the flash data for the full page load that follows...
        if response.status() == http::StatusCode::CONFLICT
            && response.headers().contains_key(::inertia::header::VERSION)
            && let Some(session) = &session
        {
            session.reflash();
        }
        if let Some(flash) = flashed {
            response.extensions_mut().insert(flash);
        }

        crate::http::middleware::cache::tag_rendered(response).await
    }
}

/// Shares the head as a lazy prop, so that it resolves after the handler and sees runtime and
/// error metadata. Partial reloads leave the head out unless they ask for it, and the client
/// keeps the last head it received.
///
/// The head prop is added after every other prop. A page or shared prop with the same name fails
/// the render, because Inertia's client adds the head prop's strings to the document head as
/// markup. On an error page, which `rescue` renders, the head replaces such a prop instead, so
/// that the error page still renders.
fn share_head(inertia: &::inertia::Inertia, context: &Context, rescue: bool) {
    let name = context.part::<crate::head::HeadConfig>().inertia_prop_name().to_owned();

    inertia.before_render(move |shared, page| {
        if !rescue {
            guard_head_prop(&name, "shared", shared.keys())?;
            guard_head_prop(&name, "page", page.keys())?;
        }

        // Look the context up when the prop resolves, since a captured one would keep the request alive...
        let prop = try_lazy(|| async {
            Context::current().map_or_else(|| Ok(Vec::new()), |context| crate::head::keyed(&context))
        });
        shared.insert(name, if rescue { prop.rescue() } else { prop });

        Ok(())
    });
}

fn guard_head_prop<'a>(name: &str, kind: &str, mut keys: impl Iterator<Item = &'a str>) -> Result<(), PropError> {
    let replaces_head = |key: &&str| {
        key.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    let Some(key) = keys.find(replaces_head) else {
        return Ok(());
    };

    Err(PropError::new(anyhow::anyhow!(
        "the {kind} prop `{key}` would replace the head that Laravel shares as the Inertia prop `{name}`: \
         rename it, or give the head another prop name with `HeadConfig::inertia_prop`"
    )))
}

async fn render_prop_failure<M: Middleware>(
    middleware: &M,
    error: Error,
    request: Option<&Arc<http::request::Parts>>,
) -> axum::response::Response {
    let (Some(context), Some(parts)) = (Context::current(), request) else {
        return error.into_response();
    };
    let request = Request::from_http(http::Request::from_parts(Parts::clone(parts), Body::empty()));

    // The failed render used up the shared props, so share them again for the error page...
    if middleware.error_page().is_some()
        && let Some(inertia) = parts.extensions.get::<::inertia::Inertia>()
    {
        match middleware.share(&request).await {
            Ok(shared) => {
                // A shared prop that failed once can fail again, and the error page must still render...
                for (key, prop) in shared {
                    inertia.share(key, prop.rescue());
                }
            }
            Err(share_error) => crate::report(share_error),
        }
        share_head(inertia, &context, true);
    }

    context.part::<crate::errors::ErrorHandler>().respond(error, &request)
}

struct AppRootView<M> {
    middleware: Arc<M>,
    failure: Arc<Mutex<Option<Error>>>,
    discovery: Option<String>,
}

impl<M: Middleware> ::inertia::RootView for AppRootView<M> {
    fn render(&self, view: &::inertia::View<'_>) -> String {
        let body = self.discovery.as_ref().map(|tag| format!("{}{tag}", view.body));
        let rendered = root_head(view).and_then(|head| {
            self.middleware.root_view(&RootPage {
                view,
                head: &head,
                body: body.as_deref().unwrap_or(view.body),
            })
        });

        match rendered {
            Ok(html) => html.into_string(),
            Err(error) => {
                let replaced = self
                    .failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .replace(error);
                // Drop an earlier failure after the lock, since it can wrap an application error...
                drop(replaced);
                String::new()
            }
        }
    }
}

/// The root view's head: the head's keyed tags, followed by the SSR elements that those tags
/// don't cover. The head is resolved again rather than read from the page's props, because a page
/// prop with the same name may have replaced it there.
fn root_head(view: &::inertia::View<'_>) -> Result<String> {
    let Some(context) = Context::current() else {
        return Ok(view.head.join("\n"));
    };

    Ok(crate::head::inertia_head(&crate::head::keyed(&context)?, view.head))
}

/// The page of a first visit, for [`Middleware::root_view`]: its body, its head elements, and
/// its data for the root view.
pub struct RootPage<'a> {
    view: &'a ::inertia::View<'a>,
    head: &'a str,
    body: &'a str,
}

impl RootPage<'_> {
    /// The page's component, props, URL, and asset version.
    #[must_use]
    pub const fn page(&self) -> &PageObject {
        self.view.page
    }

    /// The page's `<head>` elements: the [head](crate::head)'s tags with their `data-inertia`
    /// keys, followed by the elements that SSR rendered and the head doesn't cover.
    pub fn head(&self) -> Html {
        Html::raw(self.head)
    }

    /// The page's body: the page data and the element that the app mounts in. When SSR is on,
    /// the element holds the server-rendered markup.
    pub fn body(&self) -> Html {
        Html::raw(self.body)
    }

    /// Whether the page was server-side rendered.
    #[must_use]
    pub const fn ssr(&self) -> bool {
        self.view.ssr
    }

    /// The data for the root view only, from [`Page::with_view_data`].
    #[must_use]
    pub const fn view_data(&self) -> &serde_json::Map<String, serde_json::Value> {
        self.view.data
    }

    /// Returns the view `name` to render as the root view, with this data:
    ///
    /// - `page` holds the page, as in `{{ page.component }}`.
    /// - `inertia` holds the page's body, as markup.
    /// - `inertia_head` holds the page's head elements, as markup.
    /// - The page's [view data](Page::with_view_data) is added as well.
    ///
    /// ```html
    /// <head>
    ///   {{ vite("resources/js/app.tsx", "resources/js/pages/" ~ page.component ~ ".tsx") }}
    ///   {{ inertia_head }}
    /// </head>
    /// <body>
    ///   {{ inertia }}
    /// </body>
    /// ```
    #[track_caller]
    pub fn view(&self, name: &str) -> View {
        let mut data = ViewData::new();
        for (key, value) in self.view.data {
            data.insert(key.as_str(), value);
        }
        data.insert("page", self.view.page);

        crate::view::view(name, data)
            .with_html("inertia", self.body())
            .with_html("inertia_head", self.head())
    }
}

impl fmt::Debug for RootPage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootPage")
            .field("component", &self.view.page.component)
            .field("ssr", &self.view.ssr)
            .finish_non_exhaustive()
    }
}

fn error_pages(inertia: ::inertia::Inertia, component: String) -> ErrorPages {
    ErrorPages(Arc::new(move |status, message| {
        // One nested prop, so shared props such as a flashed `status` or `message` keep their values here...
        let props = props! { error => serde_json::json!({ "status": status.as_u16(), "message": message }) };

        (status, inertia.render(component.as_str(), props)).into_response()
    }))
}

fn config<T: Middleware>(middleware: &Arc<T>, failure: &Arc<Mutex<Option<Error>>>, request: &Request) -> Config {
    let settings = request.shared_config();
    let vite = crate::view::assets(&settings);
    let capture = request.extension::<devtools::Capture>().cloned();

    let config = Config::new().root_view(AppRootView {
        middleware: Arc::clone(middleware),
        failure: Arc::clone(failure),
        discovery: capture.as_ref().map(devtools::Capture::discovery),
    });
    let config = match capture {
        Some(capture) => config.observe_page(move |page| capture.page(page)),
        None => config,
    };

    let config = match middleware.version() {
        Some(version) => config.version(version),
        None => config.version_with(move || vite.manifest_hash().unwrap_or_default()),
    };

    if settings.inertia.ssr {
        config.ssr(
            HttpGateway::new()
                .hot_file(settings.app.public_path("hot"))
                .bundle(settings.app.base_path.join("bootstrap/ssr/app.js"))
                .watch(settings.app.debug),
        )
    } else {
        config
    }
}

/// Inertia keeps its flash data and validation errors in the request's [`Session`](crate::session::Session).
impl ::inertia::Session for crate::session::Session {
    async fn get(&self, key: &str) -> Option<serde_json::Value> {
        Self::get(self, key)
    }

    async fn put(&self, key: &str, value: serde_json::Value) {
        Self::put(self, key, value);
    }

    async fn pull(&self, key: &str) -> Option<serde_json::Value> {
        let stored: Option<serde_json::Value> = Self::pull(self, key);
        if key != ::inertia::session::key::ERRORS {
            return stored;
        }

        // Validation flashes its error bags under `errors`, so merge them into Inertia's, by form...
        type Bags = indexmap::IndexMap<String, ValidationErrors>;
        let Some(flashed) = Self::pull::<Bags>(self, "errors") else {
            return stored;
        };

        let mut bags: Bags = stored
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        for (form, errors) in flashed {
            bags.entry(form).or_default().merge(errors);
        }

        serde_json::to_value(bags).ok()
    }

    async fn forget(&self, key: &str) {
        Self::forget(self, key);
    }
}

impl Request {
    /// The request's [`Inertia`](Inertia), or `None` on routes that don't run Inertia's
    /// middleware. New applications run it in the `web` group. An error renderer uses it to
    /// render a page, as in `request.inertia()?.render("Billing/CardDeclined", props)`.
    pub fn inertia(&self) -> Option<Inertia> {
        self.extension::<::inertia::Inertia>().cloned().map(Inertia)
    }
}

impl crate::routing::Router {
    /// Renders an [Inertia](self) page for `GET` and `HEAD` requests, for a page that needs no
    /// handler of its own. The page receives only the shared props.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.inertia("/about", "About");
    /// }
    /// ```
    ///
    /// Like a redirect route, the route has no handler, so [`url::route`](crate::url::route)
    /// can't link to it.
    #[track_caller]
    pub fn inertia(&mut self, uri: &str, component: &str) -> &mut crate::routing::Route {
        let page = component.to_owned();
        let handler = move || {
            let page = page.clone();
            async move { render(page, Props::new()) }
        };

        let target = crate::routing::Target::Inertia(component.to_owned());
        let route = self.route(&[http::Method::GET], uri, handler, target);
        self.push(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct HandleInertiaRequests;

    impl Middleware for HandleInertiaRequests {}

    #[test]
    fn adapted_middleware_is_listed_by_its_own_type() {
        let group = MiddlewareGroup::new().with(middleware(HandleInertiaRequests));

        assert!(group.names().eq([type_name::<HandleInertiaRequests>()]));
    }
}
