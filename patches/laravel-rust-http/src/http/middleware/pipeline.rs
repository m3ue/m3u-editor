//! The middleware pipeline: the `Middleware` trait, middleware groups, and the application's middleware
//! config.

use std::any::{Any, TypeId, type_name};
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use axum::response::IntoResponse;
use axum::routing::{MethodRouter, Route};
use futures_util::future::BoxFuture;
use tower::layer::util::Stack;
use tower::util::Oneshot;
use tower::{Layer as TowerLayer, Service, ServiceExt};

use super::cors::CorsSync;
use super::limits::Limits;
use super::proxies::Proxies;
use super::{
    ConvertEmptyStringsToNull, HandleCors, InvalidProxy, SecurityHeaders, SpoofMethods, TrimStrings, TrustHosts,
    TrustProxies,
};
use crate::error::Result;
use crate::http::{Request, Response};

/// Code that runs around a request's handler, written as a type.
///
/// `handle` receives the request and the rest of the stack as [`Next`]. It may pass the request
/// on, change the request before passing it on, change the response afterward, or return its own
/// response without calling `next`. When `handle` returns an error, the error handler renders
/// the error as the response.
///
/// ```
/// use laravel::http::{Middleware, Next, Request, Response};
///
/// struct EnsureJson;
///
/// impl Middleware for EnsureJson {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         laravel::abort_unless(request.wants_json(), 406)?;
///
///         Ok(next.run(request).await)
///     }
/// }
/// ```
///
/// You attach middleware by value, so its parameters are fields that the compiler checks, as in
/// `.middleware(`[`Throttle::per_minute(60)`](super::Throttle::per_minute)`)`. If your
/// middleware is a single function, [`#[middleware]`](macro@crate::http::middleware) writes this
/// impl for you. To use a tower layer as middleware, wrap it with [`layer`].
pub trait Middleware: Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next` and returning its response.
    ///
    /// # Errors
    ///
    /// Returning an error skips the rest of the stack, and the error handler renders the
    /// error as the response.
    fn handle(&self, request: Request, next: Next) -> impl Future<Output = Result<Response>> + Send;
}

/// Extract one of a middleware function's leading arguments from the request, as a handler's
/// arguments are extracted. A rejection becomes the response, and the rest of the function doesn't
/// run.
///
/// The future is boxed so the middleware's own future doesn't name `T`. Otherwise proving that
/// future `Send` loses `T`'s lifetime bounds, and `Inject<dyn Trait>` fails with E0477.
#[doc(hidden)]
pub fn __extract<T>(request: &mut Request) -> BoxFuture<'_, std::result::Result<T, Box<Response>>>
where
    T: axum::extract::FromRequestParts<()>,
{
    Box::pin(async move {
        T::from_request_parts(request.parts_mut(), &())
            .await
            .map_err(|rejection| Box::new(Response::from_http(rejection.into_response())))
    })
}

/// What a middleware function may return: a `Response`, or a `laravel::Result<Response>`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a middleware function's result",
    label = "return `Response` or `laravel::Result<Response>`",
    note = "pass the request on with `next.run(request).await`, which returns the `Response`"
)]
pub trait __MiddlewareResult {
    fn into_result(self) -> Result<Response>;
}

impl __MiddlewareResult for Response {
    fn into_result(self) -> Result<Response> {
        Ok(self)
    }
}

impl __MiddlewareResult for Result<Response> {
    fn into_result(self) -> Result<Response> {
        self
    }
}

/// The rest of the middleware stack and the route's handler, passed to [`Middleware::handle`].
pub struct Next {
    /// The middleware in a run that shares one layer.
    chain: Arc<[Arc<dyn Chained>]>,
    /// The first middleware of `chain` that hasn't run.
    index: usize,
    /// The next layer of the route or router, after `chain`.
    layer: Route,
}

impl Next {
    /// Pass the request to the rest of the stack and return the stack's response.
    ///
    /// The error handler has already rendered any error from later in the stack, so the
    /// response may be an error page.
    pub async fn run(self, request: Request) -> Response {
        Response::from_http(self.call(request).await)
    }

    /// Each route middleware has its own layer. Run the selected middleware in that layer.
    pub(crate) fn through(self, middleware: &ChainLayer) -> Self {
        debug_assert_eq!(self.index, self.chain.len());
        Self {
            chain: Arc::clone(&middleware.chain),
            index: 0,
            layer: self.layer,
        }
    }

    fn call(self, request: Request) -> BoxFuture<'static, axum::response::Response> {
        use crate::context::Internals as _;
        crate::context::Context::with_current(|context| {
            if let Some(state) = context.request() {
                state.set_referer(request.header(http::header::REFERER));
            }
        });

        let Self { chain, index, layer } = self;
        match chain.get(index).map(Arc::clone) {
            Some(middleware) => middleware.call(
                request,
                Self {
                    chain,
                    index: index + 1,
                    layer,
                },
            ),
            None => Box::pin(call_next(layer, request.into_http())),
        }
    }
}

impl fmt::Debug for Next {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Next")
    }
}

/// A [`Middleware`] with its type erased, which renders its error as the response.
trait Chained: Send + Sync {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response>;

    /// Fast synchronous step used by [`ChainService`] for built-in global middleware to avoid
    /// per-middleware `BoxFuture` allocations and `Request::from_http` round-trips.
    fn try_sync(&self, request: axum::extract::Request, _can_skip_empty: bool) -> SyncStep {
        SyncStep::Async(request)
    }

    /// Whether this middleware is a built-in sync-capable step (used to determine if any custom
    /// middleware follows `TrimStrings` / `ConvertEmptyStringsToNull`).
    fn is_builtin_sync(&self) -> bool {
        false
    }
}

enum SyncStep {
    Continue {
        request: axum::extract::Request,
        after: Option<AfterHook>,
    },
    Respond(axum::response::Response),
    Async(axum::extract::Request),
}

enum AfterHook {
    SecurityHeaders,
    Cors {
        cors: Arc<HandleCors>,
        allow_origin: Option<http::HeaderValue>,
    },
}

impl AfterHook {
    fn apply(self, headers: &mut http::HeaderMap) {
        match self {
            Self::SecurityHeaders => SecurityHeaders::apply(headers),
            Self::Cors { cors, allow_origin } => cors.apply_after(allow_origin, headers),
        }
    }
}

/// Inline stack storage for response hooks (the default global stack needs at most 2:
/// `SecurityHeaders` and `HandleCors`).
#[derive(Default)]
struct AfterHooks {
    inline: [Option<AfterHook>; 2],
    inline_len: usize,
    extra: Vec<AfterHook>,
}

impl AfterHooks {
    fn push(&mut self, hook: AfterHook) {
        if self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = Some(hook);
            self.inline_len += 1;
        } else {
            self.extra.push(hook);
        }
    }

    fn apply_reverse(&mut self, headers: &mut http::HeaderMap) {
        for hook in self.extra.drain(..).rev() {
            hook.apply(headers);
        }
        while self.inline_len > 0 {
            self.inline_len -= 1;
            if let Some(hook) = self.inline[self.inline_len].take() {
                hook.apply(headers);
            }
        }
    }
}

struct Erased<M>(Arc<M>);

impl<M: Middleware> Chained for Erased<M> {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response> {
        let middleware = Arc::clone(&self.0);
        Box::pin(async move {
            match middleware.handle(request, next).await {
                Ok(response) => response.into_http(),
                Err(error) => error.into_response(),
            }
        })
    }
}

enum BuiltinSync {
    SecurityHeaders(Arc<SecurityHeaders>),
    TrustHosts(Arc<TrustHosts>),
    HandleCors(Arc<HandleCors>),
    SpoofMethods(Arc<SpoofMethods>),
    TrimStrings(Arc<TrimStrings>),
    ConvertEmptyStringsToNull(Arc<ConvertEmptyStringsToNull>),
}

impl Chained for BuiltinSync {
    fn call(&self, request: Request, next: Next) -> BoxFuture<'static, axum::response::Response> {
        match self {
            Self::SecurityHeaders(m) => Erased(Arc::clone(m)).call(request, next),
            Self::TrustHosts(m) => Erased(Arc::clone(m)).call(request, next),
            Self::HandleCors(m) => Erased(Arc::clone(m)).call(request, next),
            Self::SpoofMethods(m) => Erased(Arc::clone(m)).call(request, next),
            Self::TrimStrings(m) => Erased(Arc::clone(m)).call(request, next),
            Self::ConvertEmptyStringsToNull(m) => Erased(Arc::clone(m)).call(request, next),
        }
    }

    fn try_sync(&self, mut request: axum::extract::Request, can_skip_empty: bool) -> SyncStep {
        match self {
            Self::SecurityHeaders(_) => SyncStep::Continue {
                request,
                after: Some(AfterHook::SecurityHeaders),
            },
            Self::TrustHosts(hosts) => {
                let (parts, body) = request.into_parts();
                if let Err(error) = hosts.check_http(&parts) {
                    return SyncStep::Respond(error.into_response());
                }
                SyncStep::Continue {
                    request: axum::extract::Request::from_parts(parts, body),
                    after: None,
                }
            }
            Self::HandleCors(cors) => {
                let (parts, body) = request.into_parts();
                let sync = cors.check_http(&parts);
                let request = axum::extract::Request::from_parts(parts, body);
                match sync {
                    CorsSync::Skip => SyncStep::Continue { request, after: None },
                    CorsSync::Apply(allow_origin) => SyncStep::Continue {
                        request,
                        after: Some(AfterHook::Cors {
                            cors: Arc::clone(cors),
                            allow_origin,
                        }),
                    },
                    CorsSync::Preflight => SyncStep::Async(request),
                }
            }
            Self::SpoofMethods(_) => {
                if request.method() != http::Method::POST {
                    SyncStep::Continue { request, after: None }
                } else {
                    SyncStep::Async(request)
                }
            }
            Self::TrimStrings(trim) => {
                trim.apply_to_http(&mut request, can_skip_empty);
                SyncStep::Continue { request, after: None }
            }
            Self::ConvertEmptyStringsToNull(convert) => {
                convert.apply_to_http(&mut request, can_skip_empty);
                SyncStep::Continue { request, after: None }
            }
        }
    }

    fn is_builtin_sync(&self) -> bool {
        true
    }
}

fn try_downcast_builtin<M: Middleware>(middleware: M) -> std::result::Result<BuiltinSync, M> {
    let mut slot = Some(middleware);
    let any: &mut dyn Any = &mut slot;

    macro_rules! downcast {
        ($($builtin:ident),+) => {$(
            if let Some(builtin) = any.downcast_mut::<Option<$builtin>>().and_then(Option::take) {
                return Ok(BuiltinSync::$builtin(Arc::new(builtin)));
            }
        )+};
    }
    downcast!(
        SecurityHeaders,
        TrustHosts,
        HandleCors,
        SpoofMethods,
        TrimStrings,
        ConvertEmptyStringsToNull
    );

    Err(slot.expect("only a matching downcast takes the middleware"))
}

/// How an entry wraps a whole router.
#[derive(Clone)]
enum ApplyToRouter {
    Layer(Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync>),
    /// A middleware, which runs in one layer with the middleware next to it.
    Middleware(Arc<dyn Chained>),
}

/// The layer that runs a run of middleware in order, then the layer it wraps.
#[derive(Clone)]
pub struct ChainLayer {
    chain: Arc<[Arc<dyn Chained>]>,
    /// True only when this chain is the sole global middleware layer directly inside the outer
    /// `ResponseBoundary` (no custom Tower layers or global limits outside it).
    sole_global: bool,
}

impl fmt::Debug for ChainLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainLayer").finish_non_exhaustive()
    }
}

impl TowerLayer<Route> for ChainLayer {
    type Service = ChainService;

    fn layer(&self, layer: Route) -> ChainService {
        let all_builtin = self.chain.iter().all(|step| step.is_builtin_sync());
        ChainService {
            chain: Arc::clone(&self.chain),
            all_builtin,
            sole_global: self.sole_global,
            layer: Arc::new(layer),
        }
    }
}

/// Runs its middleware, handing the last one the layer it wraps as [`Next`]. The layer sits behind an `Arc`
/// for the reason [`shared`] gives.
#[derive(Clone)]
pub struct ChainService {
    chain: Arc<[Arc<dyn Chained>]>,
    all_builtin: bool,
    sole_global: bool,
    layer: Arc<Route>,
}

impl fmt::Debug for ChainService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainService").finish_non_exhaustive()
    }
}

pub struct ChainFuture(ChainFutureInner);

#[expect(
    clippy::large_enum_variant,
    reason = "Direct is the hot path and avoids boxing RouteFuture"
)]
enum ChainFutureInner {
    Immediate(Option<axum::response::Response>),
    Direct {
        fut: axum::routing::future::RouteFuture<Infallible>,
        after: AfterHooks,
    },
    Async {
        fut: BoxFuture<'static, axum::response::Response>,
        after: AfterHooks,
    },
}

impl fmt::Debug for ChainFuture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainFuture").finish_non_exhaustive()
    }
}

impl Future for ChainFuture {
    type Output = std::result::Result<axum::response::Response, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (mut response, after) = match &mut self.get_mut().0 {
            ChainFutureInner::Immediate(response) => {
                return Poll::Ready(Ok(response.take().expect("polled after completion")));
            }
            ChainFutureInner::Direct { fut, after } => (ready!(Pin::new(fut).poll(cx))?, after),
            ChainFutureInner::Async { fut, after } => (ready!(fut.as_mut().poll(cx)), after),
        };

        after.apply_reverse(response.headers_mut());
        Poll::Ready(Ok(response))
    }
}

impl Service<axum::extract::Request> for ChainService {
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = ChainFuture;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: axum::extract::Request) -> Self::Future {
        let mut after = AfterHooks::default();

        for (index, step) in self.chain.iter().enumerate() {
            match step.try_sync(request, self.all_builtin) {
                SyncStep::Continue {
                    request: next_req,
                    after: hook,
                } => {
                    request = next_req;
                    if let Some(hook) = hook {
                        after.push(hook);
                    }
                }
                SyncStep::Respond(mut response) => {
                    after.apply_reverse(response.headers_mut());
                    return ChainFuture(ChainFutureInner::Immediate(Some(response)));
                }
                SyncStep::Async(req) => {
                    let next = Next {
                        chain: Arc::clone(&self.chain),
                        index,
                        layer: Route::clone(&self.layer),
                    };
                    return ChainFuture(ChainFutureInner::Async {
                        fut: next.call(Request::from_http(req)),
                        after,
                    });
                }
            }
        }

        if self.sole_global
            && self.all_builtin
            && http_body::Body::is_end_stream(request.body())
            && request.uri().query().is_none()
        {
            use crate::context::Internals as _;
            crate::context::Context::with_current(|ctx| {
                if let Some(req) = ctx.request() {
                    req.mark_boundary_snapshot_clean();
                }
            });
        }

        let mut layer = Route::clone(&self.layer);
        ChainFuture(ChainFutureInner::Direct {
            fut: layer.call(request),
            after,
        })
    }
}

/// Wrap `router` in one layer that runs `chain` in order.
fn chained(router: axum::Router, chain: Vec<Arc<dyn Chained>>) -> axum::Router {
    router.layer(ChainLayer {
        chain: chain.into(),
        sole_global: false,
    })
}

/// Framework code that runs around the service it wraps, as `axum::middleware::from_fn` does, but
/// handed that service itself instead of a boxed [`axum::middleware::Next`].
pub trait Around: Clone + Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next` with [`call_next`].
    fn around<S>(
        self,
        request: axum::extract::Request,
        next: S,
    ) -> impl Future<Output = axum::response::Response> + Send + 'static
    where
        S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible> + Send + 'static,
        S::Future: Send;
}

/// Call `service` with `request`.
pub async fn call_next<S>(service: S, request: axum::extract::Request) -> axum::response::Response
where
    S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>,
{
    service.oneshot(request).await.unwrap_or_else(|never| match never {})
}

/// The layer that runs an [`Around`].
#[derive(Debug, Clone)]
pub struct AroundLayer<A>(pub A);

impl<A: Clone, S> TowerLayer<S> for AroundLayer<A> {
    type Service = AroundService<A, S>;

    fn layer(&self, inner: S) -> Self::Service {
        AroundService {
            around: self.0.clone(),
            inner: Arc::new(inner),
        }
    }
}

/// The service an [`AroundLayer`] makes. The service it wraps sits behind an `Arc` for the reason
/// [`shared`] gives.
#[derive(Debug)]
pub struct AroundService<A, S> {
    around: A,
    inner: Arc<S>,
}

impl<A: Clone, S> Clone for AroundService<A, S> {
    fn clone(&self) -> Self {
        Self {
            around: self.around.clone(),
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<A, S> Service<axum::extract::Request> for AroundService<A, S>
where
    A: Around,
    S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send,
{
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = futures_util::future::Map<
        BoxFuture<'static, axum::response::Response>,
        fn(axum::response::Response) -> Result<axum::response::Response, Infallible>,
    >;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // The clone that handles the call waits until it's ready...
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let next = S::clone(&self.inner);
        futures_util::FutureExt::map(Box::pin(self.around.clone().around(request, next)), Ok as fn(_) -> _)
    }
}

type ApplyToRoute = dyn Fn(MethodRouter) -> MethodRouter + Send + Sync;

#[derive(Clone)]
struct Entry {
    ids: [TypeId; 2],
    name: &'static str,
    limits: Limits,
    route: Arc<ApplyToRoute>,
    router: ApplyToRouter,
}

/// An ordered list of middleware. The first middleware runs first and wraps the rest.
///
/// You may attach a group anywhere that middleware may go, such as a route, a route group, or
/// [`MiddlewareConfig::web`]:
///
/// ```
/// # use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
/// # struct Authenticate;
/// # impl Middleware for Authenticate {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// # struct EnsureAdmin;
/// # impl Middleware for EnsureAdmin {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// fn admin() -> MiddlewareGroup {
///     MiddlewareGroup::new().with(Authenticate).with(EnsureAdmin)
/// }
/// ```
#[derive(Clone, Default)]
pub struct MiddlewareGroup {
    entries: Vec<Entry>,
}

impl MiddlewareGroup {
    /// An empty group.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add middleware to the end of the group, and return the group.
    #[must_use]
    pub fn with(mut self, middleware: impl IntoMiddleware) -> Self {
        self.append(middleware);
        self
    }

    /// Add middleware to the end of the group, so it runs last.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.extend(middleware.into_group().entries);
        self
    }

    /// Add middleware to the start of the group, so it runs first.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.splice(0..0, middleware.into_group().entries);
        self
    }

    /// Remove every middleware of the given type. The type is a [`Middleware`], or a tower layer
    /// named by its own type, such as `CorsLayer`, or as `Layer<CorsLayer>`.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        self.entries.retain(|entry| !entry.ids.contains(&TypeId::of::<M>()));
        self
    }

    pub(crate) fn without(&self, excluded: &[TypeId]) -> Self {
        let mut group = self.clone();
        group
            .entries
            .retain(|entry| !entry.ids.iter().any(|id| excluded.contains(id)));
        group
    }

    pub(crate) fn route_chain(&self, required: &[TypeId]) -> Option<ChainLayer> {
        let mut chain = Vec::with_capacity(required.len());
        for id in required {
            let entry = self.entries.iter().find(|entry| entry.ids.contains(id))?;
            let ApplyToRouter::Middleware(middleware) = &entry.router else {
                return None;
            };
            chain.push(Arc::clone(middleware));
        }
        Some(ChainLayer {
            chain: chain.into(),
            sole_global: false,
        })
    }

    /// Replace the middleware of the same type, keeping its position. If the group has no
    /// middleware of that type, it stays as it is.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group().entries;
        let is_replaced = |entry: &Entry| replacement.iter().any(|new| new.ids[0] == entry.ids[0]);

        if let Some(index) = self.entries.iter().position(is_replaced) {
            self.entries.retain(|entry| !is_replaced(entry));
            self.entries.splice(index..index, replacement);
        }
        self
    }

    /// Whether the group has middleware of the given type. The type is a [`Middleware`], or a
    /// tower layer named by its own type or as `Layer<L>`.
    #[must_use]
    pub fn contains<M: 'static>(&self) -> bool {
        self.entries.iter().any(|entry| entry.ids.contains(&TypeId::of::<M>()))
    }

    /// The full type names of the middleware, such as `laravel::http::middleware::TrimStrings`,
    /// in the order they run.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.entries.iter().map(|entry| entry.name)
    }

    /// Whether the group is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn limits(&self) -> Limits {
        self.entries
            .iter()
            .rev()
            .fold(Limits::default(), |closest, entry| closest.or(entry.limits))
    }

    pub(crate) fn apply_to_route(
        &self,
        mut route: MethodRouter,
        boundary: &dyn Fn(MethodRouter) -> MethodRouter,
    ) -> MethodRouter {
        // Layers wrap what came before, so the first middleware goes on last...
        // Each middleware's error is rendered with the request as that middleware received it...
        for entry in self.entries.iter().rev() {
            route = boundary((entry.route)(route));
        }
        route
    }

    /// Wrap a whole router in the group's middleware. The middleware runs before routing, so it
    /// may change what gets routed, such as the request method.
    ///
    /// Axum runs a router's own layers after routing, so the router becomes the fallback of an
    /// outer router, whose layers wrap the whole inner router.
    #[doc(hidden)]
    pub fn apply_to_router(&self, router: axum::Router) -> axum::Router {
        let mut router = axum::Router::new().fallback_service(router);

        // No boundary sits between these middleware, so a run of them shares one layer instead of...
        // paying for a layer each...
        let mut run = Vec::new();
        for entry in self.entries.iter().rev() {
            match &entry.router {
                ApplyToRouter::Middleware(middleware) => run.push(Arc::clone(middleware)),
                ApplyToRouter::Layer(layer) => {
                    if !run.is_empty() {
                        run.reverse();
                        router = chained(router, std::mem::take(&mut run));
                    }
                    router = layer(router);
                }
            }
        }
        if !run.is_empty() {
            run.reverse();
            router = chained(router, run);
        }

        // Publish the limits before any of the group's middleware can read the body, wherever it is...
        let limits = self.limits();
        if limits.is_empty() {
            return router;
        }

        router.layer(AroundLayer(Publish(limits)))
    }
}

/// Framework-only helpers on [`MiddlewareGroup`], kept off its public API.
pub trait MiddlewareGroupInternals {
    /// Returns a single `ChainLayer` when the group has no Tower layers or body/timeout limits,
    /// so the kernel can fuse global middleware into its own `ServiceBuilder` without an extra
    /// `axum::Router::layer` boxing hop.
    fn fast_chain(&self) -> Option<ChainLayer>;
}

impl MiddlewareGroupInternals for MiddlewareGroup {
    fn fast_chain(&self) -> Option<ChainLayer> {
        if !self.limits().is_empty() {
            return None;
        }
        let mut chain = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            match &entry.router {
                ApplyToRouter::Middleware(middleware) => chain.push(Arc::clone(middleware)),
                ApplyToRouter::Layer(_) => return None,
            }
        }
        Some(ChainLayer {
            chain: chain.into(),
            sole_global: true,
        })
    }
}

/// Publishes a group's limits for the code after it.
#[derive(Clone)]
struct Publish(Limits);

impl Around for Publish {
    fn around<S>(
        self,
        mut request: axum::extract::Request,
        next: S,
    ) -> impl Future<Output = axum::response::Response> + Send + 'static
    where
        S: Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible> + Send + 'static,
        S::Future: Send,
    {
        self.0.publish(request.extensions_mut());
        call_next(next, request)
    }
}

impl fmt::Debug for MiddlewareGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

/// A value you can attach as middleware: a [`Middleware`], a [`MiddlewareGroup`], a tower layer
/// wrapped with [`layer`], a limit such as [`LimitBody`](super::LimitBody), or a tuple of up to
/// six of these. A tuple's middleware run in order.
pub trait IntoMiddleware {
    /// Convert into a group.
    fn into_group(self) -> MiddlewareGroup;
}

impl IntoMiddleware for MiddlewareGroup {
    fn into_group(self) -> MiddlewareGroup {
        self
    }
}

impl<M: Middleware> IntoMiddleware for M {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of(self, [TypeId::of::<M>(); 2], type_name::<M>())
    }
}

impl MiddlewareGroup {
    /// A limit, which routing reads instead of running as middleware.
    pub(super) fn of_limits<M: 'static>(limits: Limits) -> Self {
        Self {
            entries: vec![Entry {
                ids: [TypeId::of::<M>(); 2],
                name: type_name::<M>(),
                limits,
                route: Arc::new(|route| route),
                router: ApplyToRouter::Layer(Arc::new(|router| router)),
            }],
        }
    }

    pub(crate) fn of<M: Middleware>(middleware: M, ids: [TypeId; 2], name: &'static str) -> Self {
        let middleware: Arc<dyn Chained> = match try_downcast_builtin(middleware) {
            Ok(builtin) => Arc::new(builtin),
            Err(middleware) => Arc::new(Erased(Arc::new(middleware))),
        };

        let for_route: Arc<[Arc<dyn Chained>]> = Arc::new([Arc::clone(&middleware)]);

        Self {
            entries: vec![Entry {
                ids,
                name,
                limits: Limits::default(),
                route: Arc::new(move |route| {
                    route.route_layer(ChainLayer {
                        chain: Arc::clone(&for_route),
                        sole_global: false,
                    })
                }),
                router: ApplyToRouter::Middleware(middleware),
            }],
        }
    }
}

/// Wrap `layer` so the service it wraps sits behind an `Arc`.
///
/// Axum clones a route's service on every call, and `from_fn` clones its inner service again, so
/// each call deep-clones every boxed layer below it: a request through `n` nested layers allocates
/// about `n²` boxes. Behind an `Arc`, a clone stops at the next layer down.
pub fn shared<L>(layer: L) -> Stack<SharedLayer, L> {
    Stack::new(SharedLayer, layer)
}

/// The layer [`shared`] puts under another layer.
#[derive(Debug, Clone, Copy)]
pub struct SharedLayer;

impl<S> TowerLayer<S> for SharedLayer {
    type Service = Shared<S>;

    fn layer(&self, inner: S) -> Shared<S> {
        Shared(Arc::new(inner))
    }
}

/// A service behind an `Arc`, which clones the service only when it's called.
#[derive(Debug)]
pub struct Shared<S>(Arc<S>);

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S, R> Service<R> for Shared<S>
where
    S: Service<R> + Clone,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Oneshot<S, R>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        // The clone that handles the call waits until it's ready...
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: R) -> Self::Future {
        S::clone(&self.0).oneshot(request)
    }
}

/// A tower layer used as middleware. You create one with [`layer`].
#[derive(Debug, Clone)]
pub struct Layer<L>(L);

/// Use a tower layer, such as `tower_http::compression::CompressionLayer`, as middleware.
///
/// The layer's service must not fail, so its error type must be `Infallible`, as it is for the
/// layers in `tower_http`.
///
/// ```
/// use laravel::http::layer;
/// use laravel::routing::Router;
/// use tower_http::cors::CorsLayer;
///
/// fn routes(route: &mut Router) {
///     route.get("/status", || async { "Up" }).middleware(layer(CorsLayer::permissive()));
/// }
/// ```
pub const fn layer<L>(layer: L) -> Layer<L> {
    Layer(layer)
}

impl<L> IntoMiddleware for Layer<L>
where
    L: TowerLayer<Route> + Clone + Send + Sync + 'static,
    L::Service: Service<axum::extract::Request, Error = Infallible> + Clone + Send + Sync + 'static,
    <L::Service as Service<axum::extract::Request>>::Response: IntoResponse + 'static,
    <L::Service as Service<axum::extract::Request>>::Future: Send + 'static,
{
    fn into_group(self) -> MiddlewareGroup {
        let for_route = self.0.clone();
        let for_router = self.0;

        MiddlewareGroup {
            entries: vec![Entry {
                ids: [TypeId::of::<L>(), TypeId::of::<Self>()],
                name: type_name::<L>(),
                limits: Limits::default(),
                route: Arc::new(move |route| route.route_layer(for_route.clone())),
                router: ApplyToRouter::Layer(Arc::new(move |router| router.layer(for_router.clone()))),
            }],
        }
    }
}

macro_rules! tuple_middleware {
    ($($name:ident),+) => {
        impl<$($name: IntoMiddleware),+> IntoMiddleware for ($($name,)+) {
            #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
            fn into_group(self) -> MiddlewareGroup {
                let ($($name,)+) = self;
                let mut group = MiddlewareGroup::new();
                $( group.append($name); )+
                group
            }
        }
    };
}

tuple_middleware!(A);
tuple_middleware!(A, B);
tuple_middleware!(A, B, C);
tuple_middleware!(A, B, C, D);
tuple_middleware!(A, B, C, D, E);
tuple_middleware!(A, B, C, D, E, F);

/// The application's middleware. The global middleware runs on every request before routing, and
/// the `web` and `api` groups run on the routes in `src/routes/web.rs` and `src/routes/api.rs`.
///
/// Before any middleware runs, the kernel applies the [trusted proxies](Self::trust_proxies). The
/// default middleware are:
///
/// - The global middleware, in order: [`SecurityHeaders`], [`TrustHosts`], [`HandleCors`],
///   [`SpoofMethods`], [`TrimStrings`], and [`ConvertEmptyStringsToNull`].
/// - The `web` group, in order: [`EncryptCookies`], [`StartSession`], and
///   [`PreventRequestForgery`].
/// - The `api` group, which is empty.
///
/// Unless middleware sets other limits, every route also has a [`LimitBody`](super::LimitBody) of
/// 2 MB for a body read into memory, a [`LimitUploads`](super::LimitUploads) of 16 MB for a
/// multipart form, and a [`Timeout`](super::Timeout) of 30 seconds.
///
/// To customize a default, call [`replace`](Self::replace). To drop one, call
/// [`remove`](Self::remove):
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::{PreventRequestForgery, TrimStrings};
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.trust_proxies(["10.0.0.0/8"]);
///     middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
///     middleware.remove::<TrimStrings>();
/// }
/// ```
#[derive(Debug, Clone)]
pub struct MiddlewareConfig {
    #[doc(hidden)]
    pub global: MiddlewareGroup,
    pub(crate) web: MiddlewareGroup,
    pub(crate) api: MiddlewareGroup,
    pub(crate) stateful_api: Option<Vec<TypeId>>,
    #[doc(hidden)]
    pub proxies: TrustProxies,
}

/// Framework-only helpers on [`MiddlewareConfig`].
pub trait MiddlewareConfigInternals {
    /// Include `M` on stateful API requests if the web group uses it.
    fn share_with_stateful_api<M: Middleware>(&mut self);
}

impl MiddlewareConfigInternals for MiddlewareConfig {
    fn share_with_stateful_api<M: Middleware>(&mut self) {
        if let Some(middleware) = &mut self.stateful_api
            && self.web.contains::<M>()
        {
            middleware.push(TypeId::of::<M>());
        }
    }
}

impl MiddlewareConfig {
    /// Trust the `X-Forwarded-*` and `Forwarded` headers from the given proxies. Each proxy is an
    /// IP address, a network such as `10.0.0.0/8`, or `*` for the proxy that calls the
    /// application, whatever its address.
    ///
    /// The kernel removes those headers from requests that come from any other address. It reads
    /// the client's address from the nearest `X-Forwarded-For` entry that isn't a trusted proxy.
    /// An application that never calls `trust_proxies` trusts no proxies, except on Laravel
    /// Cloud, where it trusts the proxy that calls it, as `*` does.
    ///
    /// # Panics
    ///
    /// Panics when a proxy isn't an IP address or network. For a list you don't control, such
    /// as one read from the environment, use [`try_trust_proxies`](Self::try_trust_proxies).
    #[track_caller]
    pub fn trust_proxies<I, S>(&mut self, proxies: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies.proxies = Proxies::at(proxies);
        self
    }

    /// Trust proxies as [`trust_proxies`](Self::trust_proxies) does, but return an error instead
    /// of panicking when a proxy isn't an IP address or network. After an error, the trusted
    /// proxies stay as they were.
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig, proxies: &str) {
    ///     if let Err(error) = middleware.try_trust_proxies(proxies.split(',')) {
    ///         tracing::warn!("trusting no proxies: {error}");
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with the first proxy that isn't an IP address or network.
    pub fn try_trust_proxies<I, S>(&mut self, proxies: I) -> Result<&mut Self, InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies.proxies = Proxies::try_at(proxies)?;
        Ok(self)
    }

    /// Trust only the given headers from the [trusted proxies](Self::trust_proxies), instead of
    /// every `X-Forwarded-*` header and `Forwarded`. The kernel removes the others from every
    /// request.
    ///
    /// Use this when a proxy sets some of the headers and passes the rest along as the client sent
    /// them. For example, a client could otherwise choose the request's host with
    /// `X-Forwarded-Host`:
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig) {
    ///     middleware.trust_proxies(["10.0.0.0/8"]);
    ///     middleware.trust_forwarded_headers(["X-Forwarded-For", "X-Forwarded-Proto"]);
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when a header isn't `Forwarded`, `X-Forwarded-For`, `X-Forwarded-Host`,
    /// `X-Forwarded-Port`, `X-Forwarded-Prefix`, or `X-Forwarded-Proto`.
    #[track_caller]
    pub fn trust_forwarded_headers<I, S>(&mut self, headers: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies.only_headers(headers);
        self
    }

    /// Trust requests for only these hosts, instead of the host in `APP_URL` and its subdomains.
    /// Each host is a name such as `example.com`, or `*.example.com` for every subdomain. To learn
    /// how Laravel checks hosts, check out [`TrustHosts`].
    pub fn trust_hosts<I, S>(&mut self, hosts: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.replace(TrustHosts::only(hosts))
    }

    /// Replace the middleware of the same type, keeping its position. `replace` looks through the
    /// global middleware and the `web` and `api` groups.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group();

        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.replace(replacement.clone());
        }
        self
    }

    /// Remove middleware of the given type from the global middleware and the `web` and `api`
    /// groups.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.remove::<M>();
        }
        self
    }

    /// Add middleware to the end of the global middleware, so it runs after the others.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.append(middleware);
        self
    }

    /// Add middleware to the start of the global middleware, so it runs before the others.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.prepend(middleware);
        self
    }

    /// Configure the `web` group, which runs on routes that use sessions, cookies, and pages.
    pub fn web(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.web);
        self
    }

    /// Configure the `api` group, which runs on API routes.
    pub fn api(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.api);
        self
    }
}

#[cfg(test)]
mod tests {
    use tower::layer::util::Identity;

    use super::*;
    use crate::http::middleware::{ConvertEmptyStringsToNull, TrimStrings};

    fn group() -> MiddlewareGroup {
        MiddlewareGroup::new()
            .with(TrimStrings::default())
            .with(layer(Identity::new()))
            .with(ConvertEmptyStringsToNull::default())
    }

    #[test]
    fn removes_middleware_by_type() {
        let mut group = group();
        group.remove::<TrimStrings>();

        assert_eq!(group.names().len(), 2);
        assert!(!group.contains::<TrimStrings>());
    }

    #[test]
    fn removes_layers_by_their_own_type_or_as_layer() {
        let mut by_type = group();
        by_type.remove::<Identity>();
        assert!(!by_type.contains::<Identity>());

        let mut as_layer = group();
        as_layer.remove::<Layer<Identity>>();
        assert!(!as_layer.names().any(|name| name == type_name::<Identity>()));
    }

    #[test]
    fn replaces_middleware_and_layers_in_place() {
        let mut group = group();
        group
            .replace(layer(Identity::new()))
            .replace(TrimStrings::except(["secret"]));

        assert_eq!(
            group.names().collect::<Vec<_>>(),
            [
                type_name::<TrimStrings>(),
                type_name::<Identity>(),
                type_name::<ConvertEmptyStringsToNull>()
            ]
        );
    }

    #[test]
    fn replacing_missing_middleware_changes_nothing() {
        let mut group = MiddlewareGroup::new().with(TrimStrings::default());

        group.replace(ConvertEmptyStringsToNull::default());

        assert!(!group.contains::<ConvertEmptyStringsToNull>());
    }
}
