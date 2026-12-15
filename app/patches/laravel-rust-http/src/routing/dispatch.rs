use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::Request;
use axum::response::Response;
use http::{HeaderValue, Method, header};
use tower::ServiceExt;

use super::domain::Domain;

pub(super) struct HostRoutes {
    pub(super) domain: Option<Domain>,
    pub(super) paths: matchit::Router<Vec<(Method, usize)>>,
    pub(super) fallbacks: matchit::Router<usize>,
    pub(super) root_fallback: Option<usize>,
    pub(super) router: axum::Router,
}

#[derive(Clone)]
pub(super) struct DomainParams(pub(super) Vec<(String, String)>);

pub(super) fn router(mut routes: Vec<HostRoutes>) -> axum::Router {
    if routes.len() == 1 && routes[0].domain.is_none() {
        return routes.pop().expect("one router").router;
    }
    let routes = Arc::new(routes);
    axum::Router::new().fallback_service(tower::service_fn(move |request| dispatch(request, Arc::clone(&routes))))
}

async fn dispatch(mut request: Request, routes: Arc<Vec<HostRoutes>>) -> Result<Response, Infallible> {
    let origin = crate::http::request::origin(request.headers(), request.uri());
    let host = crate::http::middleware::hosts::host_of(&origin);
    let mut allowed = Vec::new();
    let mut fallback = None;
    let mut generic = None;
    let mut selected = None;
    let mut refused = None;
    for routes in routes.iter() {
        let params = if let Some(domain) = &routes.domain {
            match domain.captures(host) {
                Some(params) => params,
                None => continue,
            }
        } else {
            generic = Some(routes);
            Vec::new()
        };
        if let Ok(matched) = routes.paths.at(request.uri().path()) {
            let methods = matched.value;
            let matched_method = methods
                .iter()
                .find(|(method, _)| method == request.method())
                .or_else(|| {
                    (request.method() == Method::HEAD)
                        .then(|| methods.iter().find(|(method, _)| method == Method::GET))
                        .flatten()
                });
            if let Some((_, order)) = matched_method {
                let priority = (routes.domain.is_none(), *order);
                if selected.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                    selected = Some((priority, routes, params));
                }
                continue;
            }
            if refused
                .as_ref()
                .is_none_or(|(domainless, _, _)| *domainless && routes.domain.is_some())
            {
                refused = Some((routes.domain.is_none(), routes, params.clone()));
            }
            allowed.extend(methods.iter().map(|(method, _)| method.clone()));
            if methods.iter().any(|(method, _)| method == Method::GET) {
                allowed.push(Method::HEAD);
            }
        }
        let fallback_order = routes
            .fallbacks
            .at(request.uri().path())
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

    if let Some((_, selected, params)) = selected {
        request.extensions_mut().insert(DomainParams(params));
        return selected.router.clone().oneshot(request).await;
    }

    // The host whose route refused the method answers, so an API route's `405` is JSON, and the...
    // response allows the methods of every host...
    if let Some((_, refused, params)) = refused {
        request.extensions_mut().insert(DomainParams(params));
        let mut response = refused.router.clone().oneshot(request).await?;
        response.headers_mut().insert(header::ALLOW, allow(allowed));
        return Ok(response);
    }

    let (selected, params) = fallback.map_or_else(
        || (generic.expect("a generic router is always compiled"), Vec::new()),
        |(_, selected, params)| (selected, params),
    );
    request.extensions_mut().insert(DomainParams(params));
    selected.router.clone().oneshot(request).await
}

fn allow(mut allowed: Vec<Method>) -> HeaderValue {
    allowed.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    allowed.dedup();
    let allowed = allowed.iter().map(Method::as_str).collect::<Vec<_>>().join(", ");

    allowed.parse().expect("HTTP methods form a valid header")
}
