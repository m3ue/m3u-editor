//! Cross-origin resource sharing (CORS).

use std::convert::Infallible;
use std::sync::OnceLock;

use http::{HeaderMap, HeaderValue, Method, header};
use tower::{Layer as _, ServiceExt};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer, ExposeHeaders};

use crate::config::cors::{Allowed, Cors, OriginPattern};
use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Adds CORS headers to the responses for the paths in the `cors`
/// [config section](crate::config::cors::Cors), which are `api/*` by default, and answers their
/// preflight requests. It leaves other paths alone.
///
/// `HandleCors` is global middleware, so it runs before routing and answers preflight requests
/// even though no route handles `OPTIONS`. A preflight is an `OPTIONS` request with an
/// `Access-Control-Request-Method` header. Any other `OPTIONS` request reaches its route.
///
/// When the config allows any method or header, the response allows the methods and headers that
/// the preflight asks for. With `credentials`, an allowed origin of "any" becomes the request's own
/// origin, because browsers refuse `*` with credentials.
#[derive(Debug, Default)]
pub struct HandleCors {
    prepared: OnceLock<PreparedCors>,
}

#[derive(Debug)]
struct PreparedCors {
    origin: OriginPolicy,
    allow_credentials: Option<HeaderValue>,
    expose_headers: Option<HeaderValue>,
    vary: Option<HeaderValue>,
    preflight: CorsLayer,
}

#[derive(Debug, Clone)]
enum OriginPolicy {
    Any,
    Mirror,
    List {
        exact: Vec<HeaderValue>,
        patterns: Vec<OriginPattern>,
    },
}

impl OriginPolicy {
    /// Browsers refuse a wildcard origin alongside credentials, so with credentials, an allowed
    /// origin of "any" mirrors the request's origin.
    fn new(config: &Cors) -> Self {
        let origins = match &config.origins {
            Allowed::Any if config.credentials => return Self::Mirror,
            Allowed::Any => return Self::Any,
            Allowed::Only(origins) => origins,
        };

        let (wildcards, exact): (Vec<_>, Vec<_>) = origins
            .iter()
            .cloned()
            .partition(|origin| origin.as_bytes().contains(&b'*'));
        let mut patterns = config.origin_patterns.clone();
        patterns.extend(
            wildcards
                .iter()
                .filter_map(|origin| origin.to_str().ok())
                .map(wildcard_origin_pattern),
        );
        Self::List { exact, patterns }
    }

    fn allow_origin(&self, origin: Option<&HeaderValue>) -> Option<HeaderValue> {
        match self {
            Self::Any => Some(HeaderValue::from_static("*")),
            Self::Mirror => origin.cloned(),
            Self::List { exact, patterns } => {
                let origin = origin?;
                let allowed = exact.contains(origin)
                    || origin
                        .to_str()
                        .is_ok_and(|value| patterns.iter().any(|pattern| pattern.matches(value)));
                allowed.then(|| origin.clone())
            }
        }
    }

    fn to_layer(&self) -> AllowOrigin {
        match self {
            Self::Any => AllowOrigin::any(),
            Self::Mirror => AllowOrigin::mirror_request(),
            Self::List { exact, patterns } if patterns.is_empty() => AllowOrigin::list(exact.clone()),
            Self::List { .. } => {
                let policy = self.clone();
                AllowOrigin::predicate(move |origin, _| policy.allow_origin(Some(origin)).is_some())
            }
        }
    }
}

impl PreparedCors {
    fn new(config: &Cors) -> Self {
        let origin = OriginPolicy::new(config);

        let vary_names = [
            (!matches!(origin, OriginPolicy::Any)).then_some("origin"),
            listed(&config.methods)
                .is_none()
                .then_some("access-control-request-method"),
            listed(&config.headers)
                .is_none()
                .then_some("access-control-request-headers"),
        ];
        let vary_names: Vec<&str> = vary_names.into_iter().flatten().collect();
        let vary = (!vary_names.is_empty())
            .then(|| HeaderValue::from_str(&vary_names.join(", ")).expect("vary header names are ASCII"));

        let allow_credentials = config.credentials.then_some(HeaderValue::from_static("true"));

        let exposed: Vec<&str> = exposed_headers(config).map(http::HeaderName::as_str).collect();
        let expose_headers =
            (!exposed.is_empty()).then(|| HeaderValue::from_str(&exposed.join(", ")).expect("header names are ASCII"));

        Self {
            preflight: layer(config, &origin),
            origin,
            allow_credentials,
            expose_headers,
            vary,
        }
    }

    fn apply_response_headers(&self, allow_origin: Option<HeaderValue>, headers: &mut HeaderMap) {
        if let Some(vary) = &self.vary {
            headers.append(header::VARY, vary.clone());
        }
        if let Some(credentials) = &self.allow_credentials {
            headers.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, credentials.clone());
        }
        if let Some(expose) = &self.expose_headers {
            headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, expose.clone());
        }
        if let Some(origin) = allow_origin {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
    }
}

pub(crate) enum CorsSync {
    Skip,
    Apply(Option<HeaderValue>),
    Preflight,
}

impl HandleCors {
    fn prepared(&self, config: &Cors) -> &PreparedCors {
        self.prepared.get_or_init(|| PreparedCors::new(config))
    }

    pub(crate) fn check_http(&self, parts: &http::request::Parts) -> CorsSync {
        use crate::context::Internals as _;

        let check = |config: &Cors| {
            let path = parts
                .extensions
                .get::<axum::extract::OriginalUri>()
                .map_or(&parts.uri, |original| &original.0)
                .path()
                .trim_matches('/');
            if !config
                .paths
                .iter()
                .any(|pattern| crate::str::Str::resembles(path, pattern.trim_matches('/')))
            {
                return CorsSync::Skip;
            }
            if is_preflight(parts) {
                return CorsSync::Preflight;
            }
            let prepared = self.prepared(config);
            CorsSync::Apply(prepared.origin.allow_origin(parts.headers.get(header::ORIGIN)))
        };

        if let Some(sync) = crate::context::Context::with_current(|ctx| check(&ctx.config().cors)) {
            return sync;
        }
        let shared = crate::config::config_of(&parts.extensions);
        check(&shared.cors)
    }

    pub(crate) fn apply_after(&self, allow_origin: Option<HeaderValue>, headers: &mut HeaderMap) {
        if let Some(prepared) = self.prepared.get() {
            prepared.apply_response_headers(allow_origin, headers);
        }
    }
}

impl Middleware for HandleCors {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let shared = request.shared_config();
        let config = &shared.cors;
        if !config.paths.iter().any(|path| request.resembles(path)) {
            return Ok(next.run(request).await);
        }

        let prepared = self.prepared(config);
        if !is_preflight(request.parts()) {
            let allow_origin = prepared.origin.allow_origin(request.headers().get(header::ORIGIN));
            let mut response = next.run(request).await;
            prepared.apply_response_headers(allow_origin, response.headers_mut());
            return Ok(response);
        }

        let request = request.into_http();
        let application = tower::service_fn(|_request: http::Request<_>| async move {
            #[expect(unreachable_code, reason = "CORS preflight never forwards to the inner service")]
            Ok::<axum::response::Response, Infallible>(unreachable!(
                "CORS preflight never forwards to the inner application"
            ))
        });
        let response = prepared.preflight.layer(application).oneshot(request).await;

        Ok(Response::from_http(response.unwrap_or_else(|never| match never {})))
    }
}

fn is_preflight(parts: &http::request::Parts) -> bool {
    parts.method == Method::OPTIONS && parts.headers.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// The CORS layer that answers preflight requests. When the configuration allows any method or
/// header, either as "any" or by listing `*`, the layer mirrors the methods or headers that the
/// request asks for. A wildcard never covers `Authorization`, so a request with a bearer token
/// would otherwise fail its preflight.
fn layer(config: &Cors, origin: &OriginPolicy) -> CorsLayer {
    let methods = listed(&config.methods).map_or_else(AllowMethods::mirror_request, |methods| {
        AllowMethods::list(methods.iter().cloned())
    });
    let headers = listed(&config.headers).map_or_else(AllowHeaders::mirror_request, |headers| {
        AllowHeaders::list(headers.iter().cloned())
    });

    let layer = CorsLayer::new()
        .allow_origin(origin.to_layer())
        .allow_methods(methods)
        .allow_headers(headers)
        .expose_headers(ExposeHeaders::list(exposed_headers(config).cloned()))
        .allow_credentials(config.credentials);

    match config.max_age {
        Some(max_age) => layer.max_age(*max_age),
        None => layer,
    }
}

/// The values the configuration lists, or `None` when it allows any value, either as "any" or by
/// listing `*`.
fn listed<T: AsRef<str>>(allowed: &Allowed<T>) -> Option<&[T]> {
    match allowed {
        Allowed::Only(values) if !values.iter().any(|value| value.as_ref() == "*") => Some(values),
        _ => None,
    }
}

/// The headers to expose. With credentials, browsers read an exposed `*` as a literal header name,
/// so it's left out.
fn exposed_headers(config: &Cors) -> impl Iterator<Item = &http::HeaderName> {
    config
        .exposed_headers
        .iter()
        .filter(|header| !(config.credentials && header.as_str() == "*"))
}

fn wildcard_origin_pattern(origin: &str) -> OriginPattern {
    let pattern = regex::escape(origin).replace(r"\*", ".*");
    OriginPattern::new(&pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_anything_else_exactly() {
        let wildcard = wildcard_origin_pattern("https://*.example.com");

        assert!(wildcard.matches("https://app.example.com"));
        assert!(!wildcard.matches("https://appxexample.com"));
        assert!(!wildcard.matches("https://app.example.com.attacker.dev"));
    }
}
