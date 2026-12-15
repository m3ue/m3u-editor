use std::any::Any;
use std::collections::HashMap;
use std::convert::Infallible;
use std::panic::Location;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{FromRequestParts, RawPathParams};
use axum::response::IntoResponse;
use axum::routing::{MethodFilter, MethodRouter};
use futures_util::future::BoxFuture;
use http::{Method, StatusCode};
use indexmap::IndexMap;
use serde::Serialize;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use super::assets::{Assets, ServeAssets};
use super::dispatch::DomainParams;
use super::domain::Domain;
use super::handler::{HandlerId, RouteHandler};
use super::model::__Parameter;
use super::pattern::{Placeholder, Segment, encode_text};
use super::router::{ANY, Route, ScopedBindings, Target, method_filter};
use super::url::{Params, encode_path, encode_segment};
use crate::context::{Context, Internals};
use crate::error::{Error, Result, abort};
use crate::head::Head;
use crate::http::middleware::limits::{self, Limits, RouteLimits};
use crate::http::{MiddlewareConfig, MiddlewareGroup, call_next};

/// The middleware group a route file's routes belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Web,
    Api,
}

/// The route that matched the current request. Middleware and handlers read it with
/// [`Request::current_route`](crate::http::Request::current_route).
#[derive(Debug, Clone)]
pub struct CurrentRoute {
    route: Arc<RouteIdentity>,
    pub(crate) params: Vec<(String, String)>,
}

#[derive(Debug)]
struct RouteIdentity {
    handler: Option<HandlerId>,
    handler_name: String,
    uri: Arc<str>,
    domain: Option<String>,
    group: Option<Group>,
    head: Option<Arc<Head>>,
    scoped_bindings: ScopedBindings,
    fields: Vec<(String, String)>,
    location: &'static Location<'static>,
}

impl CurrentRoute {
    /// The path of the route's handler, such as `app::http::handlers::users::show`. A route
    /// without a handler describes its target instead, such as `view about` or
    /// `redirect 302 Found → /posts`.
    #[must_use]
    pub fn handler(&self) -> &str {
        &self.route.handler_name
    }

    /// Whether the given handler handles the route, as in `route.is(users::show)`.
    #[must_use]
    pub fn is<H, T>(&self, handler: H) -> bool
    where
        H: RouteHandler<T>,
    {
        self.route.handler == Some(HandlerId::of(handler))
    }

    /// The URI pattern, such as `/users/{user}`.
    #[must_use]
    pub fn uri(&self) -> &str {
        &self.route.uri
    }

    /// The domain pattern, such as `{account}.example.com`, or `None` for a route on any host.
    ///
    /// ```
    /// use laravel::http::Request;
    ///
    /// async fn show(request: Request) -> String {
    ///     request
    ///         .current_route()
    ///         .and_then(|route| route.domain())
    ///         .unwrap_or("any host")
    ///         .to_owned()
    /// }
    /// ```
    #[must_use]
    pub fn domain(&self) -> Option<&str> {
        self.route.domain.as_deref()
    }

    /// The value of the parameter `name`, as it appeared in the request. Returns `None` when the
    /// route has no such parameter, or when the request left out an optional parameter.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The request's parameter names and values. Domain parameters come first, followed by path
    /// parameters in URI order.
    #[must_use]
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    pub(super) fn with_from_parts<R>(parts: &http::request::Parts, f: impl FnOnce(&Self) -> R) -> Option<R> {
        if let Some(route) = parts.extensions.get::<Self>() {
            return Some(f(route));
        }

        let from_context = Context::with_current(|ctx| ctx.request()?.current_route().cloned()).flatten()?;
        from_context.downcast_ref::<Self>().map(f)
    }

    pub(crate) fn group(&self) -> Option<Group> {
        self.route.group
    }

    /// Whether the model that `param` names must belong to the model of the parameter before it.
    /// That's the case when the route calls [`scope_bindings`](super::Route::scope_bindings), or
    /// when the parameter has a custom key, such as `{post:slug}`, and the route doesn't call
    /// [`without_scoped_bindings`](super::Route::without_scoped_bindings).
    pub(crate) fn scopes_binding(&self, param: &__Parameter) -> bool {
        match self.route.scoped_bindings {
            ScopedBindings::CustomKeys => param.field.is_some(),
            ScopedBindings::All => true,
            ScopedBindings::None => false,
        }
    }

    /// The field that route model binding uses to find the model for the parameter `name`, when
    /// the URI names one, as `{post:slug}` does.
    pub(crate) fn field(&self, name: &str) -> Option<&str> {
        self.route
            .fields
            .iter()
            .find(|(parameter, _)| parameter == name)
            .map(|(_, field)| field.as_str())
    }
}

/// A route as `route:list` shows it, from a [`RouteTable`].
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct RouteInfo {
    /// The HTTP methods, including `HEAD` for a `GET` route. A route that accepts every method
    /// that [`Router::any`](super::Router::any) accepts has `["ANY"]`.
    pub methods: Vec<String>,
    /// The URI pattern.
    pub uri: String,
    /// The domain pattern, or `None` for routes on any host.
    pub domain: Option<String>,
    /// The path of the handler, such as `app::http::handlers::users::show`. A route without a
    /// handler has a description instead, such as `view about`.
    pub handler: String,
    /// The type names of the route's middleware, outermost first.
    pub middleware: Vec<String>,
}

/// The application's routes, including fallbacks, from
/// [`Application::routes`](crate::foundation::Application::routes).
#[derive(Debug, Default)]
pub struct RouteTable {
    routes: Vec<RouteInfo>,
    handlers: HashMap<HandlerId, Vec<usize>>,
    /// For each name that a template's `route("..")` accepts, the handlers it can mean.
    names: HashMap<&'static str, Vec<HandlerId>>,
}

impl RouteTable {
    /// The routes in registration order, then the fallbacks.
    pub fn iter(&self) -> impl Iterator<Item = &RouteInfo> {
        self.routes.iter()
    }

    /// The number of routes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.routes.len()
    }

    /// Whether there are no routes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// The routes a handler handles.
    pub fn handled_by<H, T>(&self, handler: H) -> impl Iterator<Item = &RouteInfo>
    where
        H: RouteHandler<T>,
    {
        self.indexes(HandlerId::of(handler)).map(|index| &self.routes[index])
    }

    /// The URIs of the routes a handler handles.
    pub(crate) fn uris_of(&self, handler: HandlerId) -> impl Iterator<Item = &str> {
        self.indexes(handler).map(|index| self.routes[index].uri.as_str())
    }

    fn indexes(&self, handler: HandlerId) -> impl Iterator<Item = usize> {
        self.handlers.get(&handler).into_iter().flatten().copied()
    }

    fn record(&mut self, route: &Route, middleware: &MiddlewareConfig) {
        let group_middleware = group_middleware(route, middleware);
        let info = RouteInfo {
            methods: method_names(&route.methods),
            uri: route.uri.clone(),
            domain: route.domain.clone(),
            handler: route.target.to_string(),
            middleware: group_middleware
                .names()
                .chain(route.middleware.names())
                .map(str::to_owned)
                .collect(),
        };

        if let Some(handler) = route.target.handler() {
            if !self.handlers.contains_key(&handler) {
                for name in names(handler.name) {
                    self.names.entry(name).or_default().push(handler);
                }
            }
            self.handlers.entry(handler).or_default().push(self.routes.len());
        }
        self.routes.push(info);
    }

    #[cfg(feature = "minijinja")]
    pub(crate) fn destination_named(&self, name: &str, params: Params<'_>, origin: &str) -> Result<Destination> {
        if let Some([handler]) = self.names.get(name).map(Vec::as_slice) {
            return self.destination(*handler, params, origin);
        }

        // No handler or several: look again, in order, to explain which...
        let mut handlers: Vec<HandlerId> = self.handlers.keys().copied().collect();
        handlers.sort_unstable_by_key(|handler| handler.name);

        let matches: Vec<_> = handlers.iter().filter(|handler| is_named(handler.name, name)).collect();
        match matches.as_slice() {
            [handler] => self.destination(**handler, params, origin),
            [] => {
                let last = name.rsplit("::").next().unwrap_or(name);
                let similar: Vec<String> = handlers
                    .iter()
                    .filter(|handler| is_named(handler.name, last))
                    .map(|handler| format!("`{}`", handler.name))
                    .collect();
                let hint = if similar.is_empty() {
                    "`route:list` lists them".to_owned()
                } else {
                    format!("did you mean {}?", similar.join(", "))
                };

                Err(crate::error::fail(format!("no route's handler is `{name}`: {hint}")))
            }
            _ => Err(crate::error::fail(format!(
                "`{name}` could be the handler of more than one route: name more of its path, such as {}",
                matches
                    .iter()
                    .map(|handler| format!("`{}`", handler.name))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ))),
        }
    }

    #[doc(hidden)]
    pub fn destination(&self, handler: HandlerId, mut params: Params<'_>, origin: &str) -> Result<Destination> {
        let handler_name = handler.name;
        let (uri, domain) = self.only_route(handler)?;
        let route = || format!("{}{uri}", domain.unwrap_or_default());
        let unfilled = |unfilled: Unfilled| {
            let route = route();
            let message = match unfilled {
                Unfilled::Missing(param) => format!("missing parameter `{param}` for `{handler_name}` ({route})"),
                Unfilled::AfterOmitted { param, omitted } => format!(
                    "parameter `{param}` for `{handler_name}` ({route}) can't be filled while `{omitted}` before it is left out"
                ),
                Unfilled::Invalid { param, problem } => {
                    format!("parameter `{param}` for `{handler_name}` ({route}) can't be filled: {problem}")
                }
            };
            crate::error::fail(message)
        };

        let origin = match domain {
            Some(pattern) => {
                let domain = Domain::parse(pattern).expect("the application checked its domains when it started");
                super::domain::origin_on(&domain.host(&mut params).map_err(unfilled)?, origin)?
            }
            None => origin.to_owned(),
        };
        let path = fill(uri, &mut params).map_err(unfilled)?;

        if let Some(unused) = params.positional.first() {
            let route = route();
            return Err(crate::error::fail(format!(
                "unused parameter `{}` for `{handler_name}` ({route})",
                unused.to_route_param()
            )));
        }

        Ok(Destination { origin, path })
    }

    /// The URI and domain of the routes the handler handles. A URL can name them only when every
    /// route has the same ones.
    fn only_route(&self, handler: HandlerId) -> Result<(&str, Option<&str>)> {
        let route = |index: usize| (self.routes[index].uri.as_str(), self.routes[index].domain.as_deref());
        let mut indexes = self.indexes(handler);
        if let Some(first) = indexes.next().map(route)
            && indexes.all(|index| route(index) == first)
        {
            return Ok(first);
        }

        let mut routes: Vec<_> = self.indexes(handler).map(route).collect();
        routes.sort_unstable();
        routes.dedup();

        match routes.as_slice() {
            [route] => Ok(*route),
            [] => Err(crate::error::fail(format!(
                "`{}` doesn't handle any route",
                handler.name
            ))),
            _ => {
                let routes = routes
                    .iter()
                    .map(|(uri, domain)| format!("{}{uri}", domain.unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join(", ");

                Err(crate::error::fail(format!(
                    "`{}` handles more than one route ({routes}): give each its own handler, \
                     or make the others redirects with `route.redirect(..)`",
                    handler.name
                )))
            }
        }
    }
}

/// The names a template can give a handler in `route("..")`: the handler's whole path, and each end
/// of it that starts right after a `::`, such as `users::show` and `show` for `app::users::show`.
fn names(handler: &'static str) -> impl Iterator<Item = &'static str> {
    let starts = (2..=handler.len()).filter(move |&start| handler.as_bytes()[..start].ends_with(b"::"));
    std::iter::once(handler).chain(starts.map(move |start| &handler[start..]))
}

/// Whether `name` is one of the [`names`] of `handler`.
#[cfg(any(feature = "minijinja", test))]
fn is_named(handler: &str, name: &str) -> bool {
    handler == name || handler.strip_suffix(name).is_some_and(|parent| parent.ends_with("::"))
}

#[derive(Debug)]
pub struct Destination {
    pub origin: String,
    pub path: String,
}

impl Destination {
    pub fn url(self) -> String {
        let path = self
            .path
            .strip_prefix('/')
            .filter(|rest| rest.is_empty() || rest.starts_with('?'));
        format!("{}{}", self.origin, path.unwrap_or(&self.path))
    }
}

/// Why a route's domain or URI parameters couldn't be filled.
#[derive(Debug)]
pub(super) enum Unfilled<'a> {
    /// A required parameter has no value.
    Missing(&'a str),
    /// An optional parameter has a value, but an optional parameter before it doesn't, so the URL
    /// would read the value as the earlier parameter's.
    AfterOmitted { param: &'a str, omitted: &'a str },
    /// The value can't fill the parameter, such as a domain label with a dot, or a model without
    /// the field the parameter names, as `{post:slug}` does.
    Invalid { param: &'a str, problem: String },
}

/// Fill a URI's parameters by name, then in order. Named parameters that aren't in the URI become
/// the query string. Unused positional parameters stay in `params`.
///
/// # Errors
///
/// Fails for the first parameter that can't be filled.
fn fill<'a>(uri: &'a str, params: &mut Params<'_>) -> std::result::Result<String, Unfilled<'a>> {
    let mut path = String::new();
    let mut omitted = None;

    for segment in uri.split('/').filter(|segment| !segment.is_empty()) {
        let Segment { text, placeholder } = Segment::parse(segment);
        let Some(Placeholder {
            name,
            field,
            wildcard,
            optional,
        }) = placeholder
        else {
            path.push('/');
            path.push_str(&encode_text(&text));
            continue;
        };
        let value = params
            .take(name)
            .map(|value| value.__to_route_field(field))
            .transpose()
            .map_err(|problem| Unfilled::Invalid { param: name, problem })?
            .filter(|value| !value.is_empty());
        if optional && value.is_none() {
            omitted.get_or_insert(name);
            continue;
        }
        let value = value.ok_or(Unfilled::Missing(name))?;
        if let Some(omitted) = omitted {
            return Err(Unfilled::AfterOmitted { param: name, omitted });
        }
        path.push('/');
        path.push_str(&encode_text(&text));
        path.push_str(&if wildcard {
            encode_path(&value)
        } else {
            encode_segment(&value)
        });
    }

    if path.is_empty() {
        path.push('/');
    }

    let query: Vec<_> = std::mem::take(&mut params.named)
        .into_iter()
        .map(|(name, value)| (name, value.to_route_param()))
        .collect();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&serde_urlencoded::to_string(&query).expect("string pairs are URL encodable"));
    }

    Ok(path)
}

#[derive(Debug, Default)]
pub struct RouteFiles {
    pub(crate) routes: Vec<Route>,
    pub(crate) fallbacks: Vec<Route>,
}

/// A host's routes and fallbacks, each with its registration order, which decides which route wins
/// across hosts.
#[derive(Default)]
struct DomainRoutes {
    routes: Vec<(usize, Route)>,
    fallbacks: Vec<(usize, Route)>,
}

/// What the application puts around its routes as they're compiled.
pub struct Serving<B> {
    /// Wraps each handler, and each middleware of a route, so that an error is rendered before the middleware
    /// outside it sees the response.
    pub boundary: B,
    /// Boundary used for leaf routes with no group or route middleware, which can reuse the outer
    /// kernel boundary's `Parts` snapshot when global middleware didn't mutate the request.
    pub leaf_boundary: B,
    /// Answers a request that no route matches before the files in `public/` do, or gives the request back.
    pub unmatched: Unmatched,
}

/// A responder for requests that no route matches, as [`Serving::unmatched`] uses it.
pub type Unmatched = fn(
    axum::extract::Request,
) -> BoxFuture<'static, std::result::Result<axum::response::Response, axum::extract::Request>>;

impl<B> std::fmt::Debug for Serving<B> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Serving").finish_non_exhaustive()
    }
}

/// A response boundary layer that can wrap both bare routes (when middleware sit around them) and
/// `limits::EnforceService<Route>` directly (for routes with no group or route middleware).
pub trait BoundaryLayer:
    tower::Layer<axum::routing::Route, Service: RouteService>
    + tower::Layer<limits::EnforceService<axum::routing::Route>, Service: RouteService>
    + Clone
    + Send
    + Sync
    + 'static
{
}

impl<B> BoundaryLayer for B where
    B: tower::Layer<axum::routing::Route, Service: RouteService>
        + tower::Layer<limits::EnforceService<axum::routing::Route>, Service: RouteService>
        + Clone
        + Send
        + Sync
        + 'static
{
}

/// A service that a route's layers wrap: it answers every request with a response.
pub trait RouteService:
    tower::Service<
        axum::extract::Request,
        Response = axum::response::Response,
        Error = Infallible,
        Future: Send + 'static,
    > + Clone
    + Send
    + Sync
    + 'static
{
}

impl<S> RouteService for S where
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = Infallible,
            Future: Send + 'static,
        > + Clone
        + Send
        + Sync
        + 'static
{
}

/// Validate the routes, check that the health check at `health` hides none of them, and compile
/// them into an Axum router.
pub fn compile<B: BoundaryLayer>(
    files: RouteFiles,
    health: Option<&str>,
    middleware: &MiddlewareConfig,
    serving: &Serving<B>,
    public_path: &Path,
    assets: &Arc<Assets>,
) -> std::result::Result<(axum::Router, RouteTable), Vec<String>> {
    let (table, domains) = partition(files, middleware);

    let mut problems = Vec::new();
    let mut hosts = Vec::new();
    for (pattern, routes) in &domains {
        match compile_host(pattern.as_deref(), routes, middleware, serving, public_path, assets) {
            Ok(host) => hosts.push(host),
            Err(mut host_problems) => problems.append(&mut host_problems),
        }
    }
    if let Some(health) = health {
        problems.extend(shadowed_by_health_check(&table, health));
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    Ok((super::dispatch::router(hosts), table))
}

/// The routes the health check answers before routing can reach them, as problems.
fn shadowed_by_health_check(table: &RouteTable, health: &str) -> Vec<String> {
    table
        .iter()
        .filter(|route| route.uri == health)
        .filter_map(|route| {
            let method = route
                .methods
                .iter()
                .find(|method| matches!(method.as_str(), "GET" | "HEAD" | "ANY"))?;

            Some(format!(
                "`{method} {health}` can't be reached, since the health check answers `{health}`: \
                 give one of them another path"
            ))
        })
        .collect()
}

fn partition(files: RouteFiles, middleware: &MiddlewareConfig) -> (RouteTable, IndexMap<Option<String>, DomainRoutes>) {
    let mut table = RouteTable::default();
    // Requests that match no domain go to the host without one, so it always exists...
    let mut domains: IndexMap<Option<String>, DomainRoutes> = IndexMap::from([(None, DomainRoutes::default())]);

    for (order, route) in files.routes.into_iter().enumerate() {
        table.record(&route, middleware);
        domains
            .entry(route.domain.clone())
            .or_default()
            .routes
            .push((order, route));
    }

    // A later fallback for the same prefix, such as the application's after a package's, replaces it...
    let mut fallbacks = IndexMap::new();
    for route in files.fallbacks {
        fallbacks.insert((route.domain.clone(), route.uri.clone()), route);
    }
    for (order, route) in fallbacks.into_values().enumerate() {
        table.record(&route, middleware);
        domains
            .entry(route.domain.clone())
            .or_default()
            .fallbacks
            .push((order, route));
    }

    (table, domains)
}

fn compile_host<B: BoundaryLayer>(
    pattern: Option<&str>,
    routes: &DomainRoutes,
    middleware: &MiddlewareConfig,
    serving: &Serving<B>,
    public_path: &Path,
    assets: &Arc<Assets>,
) -> std::result::Result<super::dispatch::HostRoutes, Vec<String>> {
    let domain = pattern
        .map(Domain::parse)
        .transpose()
        .map_err(|error| vec![format!("domain `{}`: {error}", pattern.unwrap_or_default())])?;

    let mut problems = Vec::new();
    let mut routes_by_path: IndexMap<String, Vec<(&Method, usize, &Route)>> = IndexMap::new();
    let mut route_paths = Vec::new();
    for (order, route) in &routes.routes {
        let Some(paths) = check(route, domain.as_ref(), &mut problems) else {
            continue;
        };
        for path in &paths {
            let seen = routes_by_path.entry(path.clone()).or_default();
            for method in &route.methods {
                if let Some((_, _, other)) = seen.iter().find(|(seen, ..)| *seen == method) {
                    problems.push(format!(
                        "`{method} {}` is registered twice: by {} and by {}",
                        route.uri, other.target, route.target
                    ));
                }
            }
            seen.extend(route.methods.iter().map(|method| (method, *order, route)));
        }
        route_paths.push((route, paths));
    }

    let mut paths = matchit::Router::new();
    for (path, routes) in routes_by_path {
        let (_, _, first) = routes[0];
        let methods = routes
            .into_iter()
            .map(|(method, order, _)| (method.clone(), order))
            .collect();
        if let Err(error) = paths.insert(path, methods) {
            problems.push(format!(
                "`{}` ({}) can't be registered: {error}",
                first.uri, first.target
            ));
        }
    }

    let mut fallbacks = matchit::Router::new();
    let mut root_fallback = None;
    let mut fallback_paths = Vec::new();
    for (order, fallback) in &routes.fallbacks {
        if check(fallback, domain.as_ref(), &mut problems).is_none() {
            continue;
        }
        let prefixes = super::pattern::fallback_paths(&fallback.uri);
        if prefixes.is_empty() {
            root_fallback = Some(*order);
        }
        for prefix in &prefixes {
            if let Err(error) = fallbacks.insert(prefix, *order) {
                problems.push(format!("fallback `{}` can't be registered: {error}", fallback.uri));
                break;
            }
        }
        fallback_paths.push((fallback, prefixes));
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    Ok(super::dispatch::HostRoutes {
        domain,
        paths,
        fallbacks,
        root_fallback,
        router: compile_paths(
            route_paths,
            fallback_paths,
            middleware,
            serving,
            public_path,
            Arc::clone(assets),
        ),
    })
}

/// The middleware of the route's group, without the middleware the route opts out of.
fn group_middleware(route: &Route, middleware: &MiddlewareConfig) -> MiddlewareGroup {
    let group = match route.group {
        Some(Group::Web) => &middleware.web,
        Some(Group::Api) => &middleware.api,
        None => return MiddlewareGroup::new(),
    };

    group.without(&route.excluded)
}

fn compile_paths<B: BoundaryLayer>(
    routes: Vec<(&Route, Vec<String>)>,
    fallbacks: Vec<(&Route, Vec<String>)>,
    middleware: &MiddlewareConfig,
    serving: &Serving<B>,
    public_path: &Path,
    assets: Arc<Assets>,
) -> axum::Router {
    let mut by_path: IndexMap<String, (MethodRouter, Option<&Route>)> = IndexMap::new();

    for (route, paths) in routes {
        let compiled = compile_route(route, middleware, serving);

        for path in paths {
            let (method_router, api_route) = by_path.entry(path).or_default();
            *method_router = std::mem::take(method_router).merge(compiled.clone());
            if route.group == Some(Group::Api) {
                api_route.get_or_insert(route);
            }
        }
    }

    let mut router = axum::Router::new();
    for (path, (method_router, api_route)) in by_path {
        // A path with an API route answers other methods for that route, so its `405` is JSON...
        let method_router = match api_route {
            Some(route) => {
                method_router.fallback_service(axum::routing::any(method_not_allowed).layer(WithCurrentRoute {
                    route: identity(route),
                    limits: Limits::default(),
                }))
            }
            None => method_router,
        };
        router = router.route(&path, method_router);
    }

    let mut fallback = axum::Router::new();
    let mut root_fallback = None;
    for (route, paths) in fallbacks {
        let compiled = compile_route(route, middleware, serving);

        if paths.is_empty() {
            root_fallback = Some(compiled);
        } else {
            for path in paths {
                fallback = fallback.route(&path, compiled.clone());
            }
        }
    }
    let fallback =
        fallback.fallback_service(root_fallback.unwrap_or_else(|| axum::routing::get(not_found).fallback(not_found)));

    let unmatched = serving.unmatched;
    let static_files = ServeDir::new(public_path)
        .call_fallback_on_method_not_allowed(true)
        .fallback(ServeAssets { assets, fallback });

    router
        .fallback_service(axum::routing::any(move |request: axum::extract::Request| {
            let static_files = static_files.clone();
            async move {
                match unmatched(request).await {
                    Ok(response) => response,
                    Err(request) => static_files
                        .oneshot(request)
                        .await
                        .expect("file serving is infallible")
                        .into_response(),
                }
            }
        }))
        .method_not_allowed_fallback(method_not_allowed)
}

/// Axum adds `Allow`, and `OPTIONS` returns it with a successful response instead of a `405`.
async fn method_not_allowed(method: Method) -> axum::response::Response {
    if method == Method::OPTIONS {
        StatusCode::OK.into_response()
    } else {
        abort(405).into_response()
    }
}

pub(super) async fn not_found() -> Error {
    abort(404)
}

fn identity(route: &Route) -> Arc<RouteIdentity> {
    Arc::new(RouteIdentity {
        handler: route.target.handler(),
        handler_name: route.target.to_string(),
        uri: Arc::from(route.uri.as_str()),
        domain: route.domain.clone(),
        group: route.group,
        head: (!route.head.is_empty()).then(|| Arc::new(route.head.clone())),
        scoped_bindings: route.scoped_bindings,
        fields: super::pattern::fields(&route.uri),
        location: route.location,
    })
}

fn compile_route<B: BoundaryLayer>(route: &Route, middleware: &MiddlewareConfig, serving: &Serving<B>) -> MethodRouter {
    let identity = identity(route);

    let group_middleware = group_middleware(route, middleware);
    let limits = route.middleware.limits().or(group_middleware.limits());
    let is_fallback = matches!(route.target, Target::Fallback(_));

    // Without group or route middleware, as API routes usually are, one `route_layer` holds all three...
    // layers, so Axum doesn't box each into its own `Route`...
    if route.middleware.is_empty() && group_middleware.is_empty() && !is_fallback {
        return route.handler.clone().route_layer(
            tower::ServiceBuilder::new()
                .layer(WithCurrentRoute {
                    route: identity,
                    limits,
                })
                .layer(serving.leaf_boundary.clone())
                .layer(limits::Enforce)
                .into_inner(),
        );
    }

    let boundary = |method: MethodRouter| method.route_layer(serving.boundary.clone());
    let handler = route.handler.clone().layer(limits::Enforce);
    let handler = route.middleware.apply_to_route(boundary(handler), &boundary);
    let handler = group_middleware.apply_to_route(handler, &boundary);
    let current_route = WithCurrentRoute {
        route: identity,
        limits,
    };

    // A fallback's other methods skip its middleware but keep its route, so a `404` under the API...
    // prefix renders as JSON...
    if is_fallback {
        handler.fallback(not_found).layer(current_route)
    } else {
        handler.route_layer(current_route)
    }
}

/// Records the route that matched, and its parameters, before the route's middleware run.
#[derive(Clone)]
struct WithCurrentRoute {
    route: Arc<RouteIdentity>,
    limits: Limits,
}

impl<S> tower::Layer<S> for WithCurrentRoute {
    type Service = WithCurrentRouteService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        let has_path_params = self.route.uri.contains('{');
        let static_current_route = (!has_path_params && self.route.domain.is_none()).then(|| {
            Arc::new(CurrentRoute {
                route: Arc::clone(&self.route),
                params: Vec::new(),
            }) as Arc<dyn Any + Send + Sync>
        });
        WithCurrentRouteService {
            inner,
            route: Arc::clone(&self.route),
            limits: self.limits,
            has_path_params,
            static_current_route,
        }
    }
}

#[derive(Clone)]
struct WithCurrentRouteService<S> {
    inner: S,
    route: Arc<RouteIdentity>,
    limits: Limits,
    has_path_params: bool,
    static_current_route: Option<Arc<dyn Any + Send + Sync>>,
}

enum WithCurrentRouteFuture<F> {
    Immediate(Option<axum::response::Response>),
    Ready(F),
    WithParams(BoxFuture<'static, Result<axum::response::Response, Infallible>>),
}

impl<F> Future for WithCurrentRouteFuture<F>
where
    F: Future<Output = Result<axum::response::Response, Infallible>>,
{
    type Output = Result<axum::response::Response, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        // SAFETY: inner futures are structurally pinned and never moved out of `self`.
        match unsafe { self.get_unchecked_mut() } {
            Self::Immediate(resp) => Poll::Ready(Ok(resp.take().expect("polled after completion"))),
            Self::Ready(fut) => unsafe { Pin::new_unchecked(fut) }.poll(cx),
            Self::WithParams(fut) => fut.as_mut().poll(cx),
        }
    }
}

impl<S> tower::Service<axum::extract::Request> for WithCurrentRouteService<S>
where
    S: tower::Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = WithCurrentRouteFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        if !self.has_path_params {
            let (mut parts, body) = request.into_parts();
            let params = if self.route.domain.is_some() {
                parts
                    .extensions
                    .remove::<DomainParams>()
                    .map_or_else(Vec::new, |domain| domain.0)
            } else {
                Vec::new()
            };
            if let Some(response) = attach_current_route(
                &mut parts,
                Arc::clone(&self.route),
                params,
                self.static_current_route.as_ref(),
                self.limits,
            ) {
                return WithCurrentRouteFuture::Immediate(Some(response));
            }
            return WithCurrentRouteFuture::Ready(self.inner.call(axum::extract::Request::from_parts(parts, body)));
        }

        let ready = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, ready);
        let route = Arc::clone(&self.route);
        let limits = self.limits;
        WithCurrentRouteFuture::WithParams(Box::pin(async move {
            Ok(with_current_route(request, inner, route, limits).await)
        }))
    }
}

fn attach_current_route(
    parts: &mut http::request::Parts,
    route: Arc<RouteIdentity>,
    params: Vec<(String, String)>,
    static_current_route: Option<&Arc<dyn Any + Send + Sync>>,
    limits: Limits,
) -> Option<axum::response::Response> {
    // Before the route's middleware run, so pages, logs, and errors they render see the route's metadata...
    let mut recorded = false;
    let mut params = Some(params);
    Context::with_current(|context| {
        if let Some(request) = context.request() {
            request.set_route(Arc::clone(&route.uri));
            request.set_route_location(route.location);
            let current = match static_current_route {
                Some(prebuilt) => Arc::clone(prebuilt),
                None => Arc::new(CurrentRoute {
                    route: Arc::clone(&route),
                    params: params.take().unwrap_or_default(),
                }),
            };
            request.set_current_route(current);
            recorded = true;
        }
        if let Some(head) = &route.head {
            crate::head::change(context, |request| request.route = Some(Arc::clone(head)));
        }
    });
    if let Some(span) = parts.extensions.get::<crate::foundation::telemetry::RequestSpan>() {
        span.0.record("route", route.uri.as_ref());
        span.0.record("http.route", route.uri.as_ref());
        #[cfg(feature = "opentelemetry")]
        {
            let method = crate::foundation::telemetry::http_method(parts.method.as_str()).name;
            crate::foundation::telemetry::rename(&span.0, format!("{method} {}", route.uri));
        }
    }
    if !recorded {
        parts.extensions.insert(crate::container::RouteLocation(route.location));
        parts.extensions.insert(CurrentRoute {
            route,
            params: params.take().unwrap_or_default(),
        });
    }
    if !limits.is_empty() {
        parts.extensions.insert(RouteLimits(limits));
    }
    if let Err(error) = limits::check_length(parts) {
        return Some(error.into_response());
    }
    None
}

async fn with_current_route<S>(
    request: axum::extract::Request,
    next: S,
    route: Arc<RouteIdentity>,
    limits: Limits,
) -> axum::response::Response
where
    S: tower::Service<axum::extract::Request, Response = axum::response::Response, Error = Infallible>,
{
    let (mut parts, body) = request.into_parts();
    let mut params: Vec<_> = match RawPathParams::from_request_parts(&mut parts, &()).await {
        Ok(params) => params
            .iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
        Err(RawPathParamsRejection::InvalidUtf8InPathParam(_)) => return abort(404).into_response(),
        Err(_) => Vec::new(),
    };

    if route.domain.is_some()
        && let Some(DomainParams(mut domain)) = parts.extensions.remove::<DomainParams>()
    {
        domain.append(&mut params);
        params = domain;
    }
    if let Some(response) = attach_current_route(&mut parts, route, params, None, limits) {
        return response;
    }

    call_next(next, axum::extract::Request::from_parts(parts, body)).await
}

/// The paths a route matches, or `None` when it can't be registered, after recording why.
fn check(route: &Route, domain: Option<&Domain>, problems: &mut Vec<String>) -> Option<Vec<String>> {
    if let Some(problem) = &route.problem {
        problems.push(format!("`{}` ({}): {problem}", route.uri, route.target));
        return None;
    }
    let paths = match super::pattern::paths(&route.uri) {
        Ok(paths) => paths,
        Err(error) => {
            problems.push(format!("`{}`: {error}", route.uri));
            return None;
        }
    };
    let path_parameters: Vec<_> = route
        .uri
        .split('/')
        .filter_map(|segment| {
            let placeholder = Segment::parse(segment).placeholder?;
            Some((placeholder.name, placeholder.optional))
        })
        .collect();
    if let Some(domain) = domain {
        for name in domain
            .parameters()
            .filter(|name| path_parameters.iter().any(|(path_name, _)| path_name == name))
        {
            problems.push(format!(
                "`{}`: parameter `{name}` appears in both the domain and path",
                route.uri
            ));
        }
    }
    if let Target::Redirect { to: destination, .. } = &route.target {
        let domain_parameters = domain.into_iter().flat_map(Domain::parameters);
        let parameters: Vec<_> = domain_parameters
            .map(|name| (name, false))
            .chain(path_parameters)
            .collect();
        if let Err(error) = super::redirect::check(destination, &parameters) {
            problems.push(format!("`{}` redirects to `{destination}`: {error}", route.uri));
        }
    }
    if method_filter(&route.methods).is_none() {
        problems.push(unroutable_methods(route));
        return None;
    }

    Some(paths)
}

fn unroutable_methods(route: &Route) -> String {
    let unsupported: Vec<String> = route
        .methods
        .iter()
        .filter(|method| MethodFilter::try_from((*method).clone()).is_err())
        .map(|method| format!("`{method}`"))
        .collect();

    if unsupported.is_empty() {
        format!("`{}` ({}) has no HTTP methods", route.uri, route.target)
    } else {
        format!(
            "`{}` ({}) uses {}, which the router doesn't support",
            route.uri,
            route.target,
            unsupported.join(", ")
        )
    }
}

fn method_names(methods: &[Method]) -> Vec<String> {
    if ANY.iter().all(|method| methods.contains(method)) {
        return vec!["ANY".to_owned()];
    }

    let mut names: Vec<String> = methods.iter().map(ToString::to_string).collect();
    if methods.contains(&Method::GET) && !methods.contains(&Method::HEAD) {
        names.push("HEAD".to_owned());
    }
    names
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn params(positional: &[&'static str], named: &[(&str, &'static str)]) -> Params<'static> {
        Params {
            positional: positional.iter().map(|value| Box::new(*value) as _).collect(),
            named: named
                .iter()
                .map(|(key, value)| ((*key).to_owned(), Box::new(*value) as _))
                .collect(),
        }
    }

    #[rstest]
    #[case::without_parameters("/", params(&[], &[]), "/")]
    #[case::positional("/users/{user}", params(&["1"], &[]), "/users/1")]
    #[case::named_and_encoded("/users/{user}", params(&[], &[("user", "a b")]), "/users/a%20b")]
    #[case::several_positional("/posts/{post}/comments/{comment}", params(&["1", "2"], &[]), "/posts/1/comments/2")]
    #[case::named_then_positional(
        "/posts/{post}/comments/{comment}",
        params(&["2"], &[("post", "1")]),
        "/posts/1/comments/2"
    )]
    #[case::extra_named_in_the_query("/", params(&[], &[("page", "2")]), "/?page=2")]
    #[case::wildcard_keeps_slashes("/files/{*path}", params(&["docs/a b.pdf"], &[]), "/files/docs/a%20b.pdf")]
    #[case::after_static_text("/user-{id}", params(&["42"], &[]), "/user-42")]
    #[case::named_after_static_text("/user-{id}", params(&[], &[("id", "42")]), "/user-42")]
    #[case::escaped_braces("/{{hello}}/{id}", params(&["1"], &[]), "/%7Bhello%7D/1")]
    #[case::escaped_braces_before_a_parameter("/{{x}}-{id}", params(&["1"], &[]), "/%7Bx%7D-1")]
    #[case::non_ascii_text("/café/{id}", params(&["1"], &[]), "/caf%C3%A9/1")]
    #[case::sub_delimiters_and_percent_escapes("/@a:b+c/caf%C3%A9", params(&[], &[]), "/@a:b+c/caf%C3%A9")]
    #[case::dot_segment_values("/tags/{tag}", params(&[".."], &[]), "/tags/%2E%2E")]
    #[case::dot_segments_in_wildcards("/files/{*path}", params(&["./a/../b"], &[]), "/files/%2E/a/%2E%2E/b")]
    #[case::dots_within_a_segment("/files/{name}", params(&["...a.b"], &[]), "/files/...a.b")]
    fn fills_route_parameters(#[case] uri: &str, #[case] mut params: Params<'_>, #[case] expected: &str) {
        assert_eq!(fill(uri, &mut params).unwrap(), expected);
    }

    #[rstest]
    #[case::nested("app::http::handlers::users::show")]
    #[case::without_a_module("show")]
    #[case::generic("app::handlers::show<app::models::User>")]
    #[case::closure("app::routes::{{closure}}")]
    #[case::three_colons("app:::show")]
    #[case::ending_in_a_separator("app::")]
    #[case::non_ascii("app::café::show")]
    fn a_handler_is_named_by_each_end_of_its_path_after_a_separator(#[case] handler: &'static str) {
        let names: Vec<_> = names(handler).collect();
        let mut distinct = names.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), names.len(), "{names:?}");

        let boundaries: Vec<_> = (0..=handler.len()).filter(|&at| handler.is_char_boundary(at)).collect();
        for &start in &boundaries {
            for &end in boundaries.iter().filter(|&&end| end >= start) {
                let name = &handler[start..end];
                assert_eq!(
                    names.contains(&name),
                    is_named(handler, name),
                    "`{name}` of `{handler}`"
                );
            }
        }
    }
}
