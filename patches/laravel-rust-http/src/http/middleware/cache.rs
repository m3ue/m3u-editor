//! Cache control and conditional responses.

use std::time::Duration;

use axum::body::Body;
use http::{HeaderValue, Method, StatusCode, header};
use http_body_util::BodyExt;
use jiff::ZonedDateTimeArithmetic;
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Sets `Cache-Control` on the responses of the routes it's attached to. With
/// [`etag`](CacheHeaders::etag), it also tags responses so browsers and CDNs can revalidate them
/// with a `304 Not Modified`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::CacheHeaders;
/// use laravel::time::ToSpan;
///
/// # async fn pricing() {}
/// # fn routes(route: &mut Router) {
/// route
///     .get("/pricing", pricing)
///     .middleware(CacheHeaders::new().public().max_age(5.minutes()).etag());
/// # }
/// ```
///
/// The middleware changes only successful responses to `GET` and `HEAD` requests, so error pages
/// are never cached. A `Cache-Control` header that the handler sets itself wins.
///
/// With `etag`, a `200` response whose body is in memory and at most 1 MB gets an `ETag` computed
/// from its contents, unless it already has one. A request whose `If-None-Match` header lists that
/// tag gets a `304 Not Modified` response with no body. An Inertia page gets its tag once it's
/// rendered. Streamed responses and files get no tag.
///
/// The `web` group sets cookies on its responses, such as the session cookie, and shared caches
/// shouldn't keep a response that sets cookies. Use `public` only on routes outside the `web`
/// group.
#[derive(Debug, Clone, Default)]
#[must_use = "cache headers do nothing unless they're added as middleware"]
pub struct CacheHeaders {
    visibility: Option<Visibility>,
    no_cache: bool,
    no_store: bool,
    must_revalidate: bool,
    max_age: Option<Duration>,
    s_maxage: Option<Duration>,
    immutable: bool,
    etag: bool,
}

#[derive(Debug, Clone, Copy)]
enum Visibility {
    Public,
    Private,
}

impl CacheHeaders {
    /// Cache headers with no directives. Until you add a directive, the middleware sets no
    /// `Cache-Control` header.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `public`, so shared caches such as CDNs may keep the response. Replaces
    /// [`private`](Self::private).
    pub fn public(mut self) -> Self {
        self.visibility = Some(Visibility::Public);
        self
    }

    /// Add `private`, so only the user's own browser may keep the response. Replaces
    /// [`public`](Self::public).
    pub fn private(mut self) -> Self {
        self.visibility = Some(Visibility::Private);
        self
    }

    /// Add `no-cache`, so caches must check with the server before using a kept response.
    pub fn no_cache(mut self) -> Self {
        self.no_cache = true;
        self
    }

    /// Add `no-store`, so caches must not keep the response at all.
    pub fn no_store(mut self) -> Self {
        self.no_store = true;
        self
    }

    /// Add `must-revalidate`, so caches must check with the server once the response is stale.
    pub fn must_revalidate(mut self) -> Self {
        self.must_revalidate = true;
        self
    }

    /// Add `immutable`, for a response that never changes while it's fresh, such as a versioned
    /// asset.
    pub fn immutable(mut self) -> Self {
        self.immutable = true;
        self
    }

    /// Set `max-age`, how long the response stays fresh, such as `5.minutes()`. The header holds
    /// whole seconds, rounded down. When you call this more than once, the last age wins.
    pub fn max_age(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.max_age = Some(crate::clock::exact_duration(age));
        self
    }

    /// Set `s-maxage`, how long the response stays fresh in shared caches such as CDNs. The header
    /// holds whole seconds, rounded down. When you call this more than once, the last age wins.
    pub fn s_maxage(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.s_maxage = Some(crate::clock::exact_duration(age));
        self
    }

    /// Give responses an `ETag` computed from their contents, and answer a request whose
    /// `If-None-Match` header lists that tag with a `304 Not Modified`.
    pub const fn etag(mut self) -> Self {
        self.etag = true;
        self
    }

    fn cache_control(&self) -> String {
        let mut directives = Vec::new();
        match self.visibility {
            Some(Visibility::Public) => directives.push("public".to_owned()),
            Some(Visibility::Private) => directives.push("private".to_owned()),
            None => {}
        }
        let flags = [
            (self.no_cache, "no-cache"),
            (self.no_store, "no-store"),
            (self.must_revalidate, "must-revalidate"),
        ];
        directives.extend(
            flags
                .into_iter()
                .filter(|(set, _)| *set)
                .map(|(_, flag)| flag.to_owned()),
        );
        if let Some(age) = self.max_age {
            directives.push(format!("max-age={}", age.as_secs()));
        }
        if let Some(age) = self.s_maxage {
            directives.push(format!("s-maxage={}", age.as_secs()));
        }
        if self.immutable {
            directives.push("immutable".to_owned());
        }

        directives.join(", ")
    }
}

const ETAG_LIMIT: u64 = 1024 * 1024;

impl Middleware for CacheHeaders {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let cacheable = matches!(*request.method(), Method::GET | Method::HEAD);
        let if_none_match = request.header(header::IF_NONE_MATCH).map(str::to_owned);

        let mut response = next.run(request).await;
        if !cacheable || !response.status().is_success() {
            return Ok(response);
        }

        let cache_control = self.cache_control();
        if !cache_control.is_empty()
            && !response.headers().contains_key(header::CACHE_CONTROL)
            && let Ok(value) = HeaderValue::try_from(cache_control)
        {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }

        if !self.etag {
            return Ok(response);
        }

        // Inertia renders its page after the route's middleware, so tag the page after rendering...
        #[cfg(feature = "inertia")]
        if ::inertia::axum::is_render(&response) {
            response.extensions_mut().insert(PendingEtag(if_none_match));
            return Ok(response);
        }

        tag(response, if_none_match.as_deref()).await
    }
}

#[cfg(feature = "inertia")]
#[derive(Debug, Clone)]
struct PendingEtag(Option<String>);

#[cfg(feature = "inertia")]
pub(crate) async fn tag_rendered(mut response: Response) -> Result<Response> {
    match response.extensions_mut().remove::<PendingEtag>() {
        Some(PendingEtag(if_none_match)) => tag(response, if_none_match.as_deref()).await,
        None => Ok(response),
    }
}

async fn tag(response: Response, if_none_match: Option<&str>) -> Result<Response> {
    let in_memory = http_body::Body::size_hint(response.body())
        .exact()
        .is_some_and(|length| length <= ETAG_LIMIT);
    if response.status() != StatusCode::OK || !in_memory || response.headers().contains_key(header::ETAG) {
        return Ok(response);
    }

    let (mut parts, body) = response.into_http().into_parts();
    let bytes = body.collect().await.map(http_body_util::Collected::to_bytes)?;
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(&bytes)[..16]));
    parts
        .headers
        .insert(header::ETAG, HeaderValue::try_from(etag.as_str())?);

    if if_none_match.is_some_and(|tags| matches_etag(tags, &etag)) {
        parts.status = StatusCode::NOT_MODIFIED;
        for name in [header::CONTENT_LENGTH, header::CONTENT_TYPE, header::CONTENT_ENCODING] {
            parts.headers.remove(name);
        }
        return Ok(Response::from_http(http::Response::from_parts(parts, Body::empty())));
    }

    Ok(Response::from_http(http::Response::from_parts(
        parts,
        Body::from(bytes),
    )))
}

/// Whether an `If-None-Match` list matches the tag, either with `*` or with the tag itself. Weak
/// and strong tags both match, because `If-None-Match` uses weak comparison.
fn matches_etag(tags: &str, etag: &str) -> bool {
    tags.split(',')
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == "*" || tag == etag)
}
