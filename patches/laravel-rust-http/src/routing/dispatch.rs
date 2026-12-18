use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use http::{HeaderValue, Method, StatusCode, header};
use tower::ServiceExt;

use super::domain::Domain;
use super::table::{RouteIdentity, attach_current_route};
use crate::error::abort;
use crate::http::middleware::limits::Limits;

pub(super) struct HostRoutes {
    pub(super) domain: Option<Domain>,
    pub(super) methods: Vec<MethodRoutes>,
    pub(super) fallbacks: matchit::Router<usize>,
    pub(super) root_fallback: Option<usize>,
    pub(super) fallback: MethodRouter,
}

impl HostRoutes {
    fn match_method(&self, method: &Method, path: &str) -> Option<(usize, &axum::Router)> {
        let lookup = |target: &Method| {
            let entry = self.methods.iter().find(|entry| entry.method == *target)?;
            let matched = entry.paths.at(path).ok()?;
            Some((matched.value, &entry.router))
        };

        let found = lookup(method);
        if *method != Method::HEAD {
            return found.map(|(matched, router)| (matched.order, router));
        }

        // A `GET` route also answers `HEAD`, so compare both trees and keep `HEAD` on a tie...
        let (matched, router) = match (found, lookup(&Method::GET)) {
            (Some(head), Some(get)) if is_more_specific(&get.0.pattern, &head.0.pattern) => get,
            (Some(head), _) => head,
            (None, get) => get?,
        };

        Some((matched.order, router))
    }
}

/// Whether `left` outranks `right` in `matchit` for a path both patterns match: static segments
/// beat wildcards, longer static prefixes beat shorter ones, and `{param}` beats `{*catchall}`.
fn is_more_specific(left: &str, right: &str) -> bool {
    let rank = |segment: &str| match segment.find('{') {
        None => (usize::MAX, true),
        Some(prefix) => (prefix, !segment[prefix + 1..].starts_with('*')),
    };

    left.split('/').map(rank).gt(right.split('/').map(rank))
}

/// One method's routes, matched apart from other methods' so that a static path on one method
/// can't hide a parameter on another.
pub(super) struct MethodRoutes {
    pub(super) method: Method,
    pub(super) paths: matchit::Router<RouteMatch>,
    pub(super) router: axum::Router,
}

pub(super) struct RouteMatch {
    pub(super) order: usize,
    /// The path the route was registered with, such as `/posts/{post}`.
    pub(super) pattern: Box<str>,
    /// The route, when it's an API route, so a `405` for its path renders as JSON.
    pub(super) api: Option<Arc<RouteIdentity>>,
}

#[derive(Clone)]
pub(super) struct DomainParams(pub(super) Vec<(String, String)>);

pub(super) fn router(routes: Vec<HostRoutes>) -> axum::Router {
    let routes = Arc::new(routes);
    axum::Router::new().fallback_service(tower::service_fn(move |request| dispatch(request, Arc::clone(&routes))))
}

async fn dispatch(mut request: Request, routes: Arc<Vec<HostRoutes>>) -> Result<Response, Infallible> {
    // Only the generic host has no domain, so an application without domain routes never needs the host.
    let origin = (routes.len() > 1).then(|| crate::http::request::origin(request.headers(), request.uri()));
    let host = origin.as_deref().map_or("", crate::http::middleware::hosts::host_of);
    let hosts = || {
        routes.iter().filter_map(|routes| match &routes.domain {
            Some(domain) => domain.captures(host).map(|params| (routes, params)),
            None => Some((routes, Vec::new())),
        })
    };
    let path = request.uri().path();
    let method = request.method();

    let mut selected = None;
    for (routes, params) in hosts() {
        if let Some((order, router)) = routes.match_method(method, path) {
            let priority = (routes.domain.is_none(), order);
            if selected.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                selected = Some((priority, router, params));
            }
        }
    }
    if let Some((_, router, params)) = selected {
        if !params.is_empty() {
            request.extensions_mut().insert(DomainParams(params));
        }
        return router.clone().oneshot(request).await;
    }

    let mut allowed = Vec::new();
    let mut refused = None;
    for (routes, params) in hosts() {
        for entry in &routes.methods {
            let Ok(matched) = entry.paths.at(path) else {
                continue;
            };
            allowed.push(entry.method.clone());
            if entry.method == Method::GET {
                allowed.push(Method::HEAD);
            }
            let priority = (
                routes.domain.is_none(),
                matched.value.api.is_none(),
                matched.value.order,
            );
            if refused.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                refused = Some((priority, matched, params.clone()));
            }
        }
    }
    // The host whose route refused the method answers, so an API route's `405` is JSON, and the...
    // response allows the methods of every host...
    if let Some((_, matched, mut params)) = refused {
        let options = method == Method::OPTIONS;
        let api = matched.value.api.clone();
        params.extend(
            matched
                .params
                .iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned())),
        );
        let (mut parts, _) = request.into_parts();
        if let Some(route) = api
            && let Some(response) = attach_current_route(&mut parts, route, params, None, Limits::default())
        {
            return Ok(response);
        }
        let mut response = if options {
            StatusCode::OK.into_response()
        } else {
            abort(405).into_response()
        };
        response.headers_mut().insert(header::ALLOW, allow(allowed));
        return Ok(response);
    }

    let mut generic = None;
    let mut fallback = None;
    for (routes, params) in hosts() {
        if routes.domain.is_none() {
            generic = Some(routes);
        }
        let fallback_order = routes
            .fallbacks
            .at(path)
            .ok()
            .map(|matched| *matched.value)
            .or(routes.root_fallback);
        if let Some(order) = fallback_order {
            let priority = (routes.domain.is_none(), order);
            if fallback.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                fallback = Some((priority, routes, params));
            }
        }
    }
    let (selected, params) = fallback.map_or_else(
        || (generic.expect("a generic router is always compiled"), Vec::new()),
        |(_, selected, params)| (selected, params),
    );
    request.extensions_mut().insert(DomainParams(params));
    selected.fallback.clone().oneshot(request).await
}

fn allow(mut allowed: Vec<Method>) -> HeaderValue {
    allowed.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    allowed.dedup();
    let allowed = allowed.iter().map(Method::as_str).collect::<Vec<_>>().join(", ");

    allowed.parse().expect("HTTP methods form a valid header")
}
