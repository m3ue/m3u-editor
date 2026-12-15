//! Limits on handling a request: how large its body may be, how large a form's uploads may be,
//! and how long the handler may take.
//!
//! Each limit is a middleware value that you may attach anywhere middleware go: on every request,
//! on a group, or on a single route. The limits don't run as middleware. Instead, routing reads
//! them, and the limit closest to the route wins. Laravel checks a body's declared length as soon
//! as the request is routed, and enforces the other limits around the route's handler.

use std::fmt;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request as HttpRequest;
use axum::response::{IntoResponse, Response as HttpResponse};
use http::{HeaderMap, header};
use http_body_util::Limited;
use jiff::ZonedDateTimeArithmetic;

use crate::error::Error;
use crate::http::request::BodyKind;
use crate::http::{IntoMiddleware, MiddlewareGroup};
use crate::time::ExactDuration;

/// The largest request body, in bytes, that Laravel reads into memory. The limit applies to JSON,
/// URL-encoded forms, and raw bodies.
///
/// The default is 2 MB, because parsed JSON takes several times its size in memory. When a body's
/// `Content-Length` is larger, the request fails with `413 Content Too Large` before the route's
/// middleware and handler run, whether or not they read the body. When a body arrives without a
/// length, the request fails once the input, an extractor such as `Json`, or a middleware reads
/// past the limit. For JSON bodies, `LimitBody` also caps the cumulative byte length of all keys
/// (each counted with its enclosing keys) at ten times the body limit (20 MB by default).
///
/// Multipart forms, whose files stream to disk, are held to [`LimitUploads`] instead. A multipart
/// form's text fields are read into memory, though, so those fields together are also held to
/// `LimitBody`.
///
/// A limit's position among the middleware doesn't matter. The limit on a route, or on its group,
/// applies to everything that reads the body, including group middleware such as
/// [`PreventRequestForgery`](crate::session::PreventRequestForgery). Global middleware run before
/// routing, so they only know the global limit.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::LimitBody;
///
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.post("/imports", store).middleware(LimitBody::megabytes(10));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitBody(Option<usize>);

impl LimitBody {
    pub(crate) const DEFAULT: Self = Self::megabytes(2);

    /// Allow bodies of up to this many bytes.
    #[must_use]
    pub const fn bytes(bytes: usize) -> Self {
        Self(Some(bytes))
    }

    /// Allow bodies of up to this many megabytes, of 1,048,576 bytes each.
    #[must_use]
    pub const fn megabytes(megabytes: usize) -> Self {
        Self::bytes(megabytes * 1024 * 1024)
    }

    /// Allow bodies of any size, such as for a route that reads its body as a stream.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }
}

impl IntoMiddleware for LimitBody {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of_limits::<Self>(Limits {
            body: Some(self),
            ..Limits::default()
        })
    }
}

/// The largest multipart form, in bytes, including the files that stream to disk.
///
/// The default is 16 MB. A larger form fails with `413 Content Too Large`. When the form's
/// `Content-Length` is over the limit, it fails before the route's middleware and handler run. As
/// with [`LimitBody`], the limit closest to the route wins.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::LimitUploads;
///
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.post("/videos", store).middleware(LimitUploads::megabytes(500));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitUploads(Option<usize>);

impl LimitUploads {
    pub(crate) const DEFAULT: Self = Self::megabytes(16);

    /// Allow forms of up to this many bytes.
    #[must_use]
    pub const fn bytes(bytes: usize) -> Self {
        Self(Some(bytes))
    }

    /// Allow forms of up to this many megabytes, of 1,048,576 bytes each.
    #[must_use]
    pub const fn megabytes(megabytes: usize) -> Self {
        Self::bytes(megabytes * 1024 * 1024)
    }

    /// Allow forms of any size.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }
}

impl IntoMiddleware for LimitUploads {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of_limits::<Self>(Limits {
            upload: Some(self),
            ..Limits::default()
        })
    }
}

/// The limits a group of middleware sets, if any.
#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    body: Option<LimitBody>,
    upload: Option<LimitUploads>,
    timeout: Option<Timeout>,
}

impl Limits {
    pub(crate) fn or(self, outer: Self) -> Self {
        Self {
            body: self.body.or(outer.body),
            upload: self.upload.or(outer.upload),
            timeout: self.timeout.or(outer.timeout),
        }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.body.is_none() && self.upload.is_none() && self.timeout.is_none()
    }

    pub(crate) fn publish(self, extensions: &mut http::Extensions) {
        if let Some(body) = self.body {
            extensions.insert(body);
        }
        if let Some(upload) = self.upload {
            extensions.insert(upload);
        }
        if let Some(timeout) = self.timeout {
            extensions.insert(timeout);
        }
    }
}

/// The limit closest to a request's route: the route's own limit, or else the limit the global
/// middleware published.
fn closest<T: Copy + Send + Sync + 'static>(extensions: &http::Extensions, of: fn(Limits) -> Option<T>) -> Option<T> {
    extensions
        .get::<RouteLimits>()
        .and_then(|route| of(route.0))
        .or_else(|| extensions.get().copied())
}

/// The most bytes a request's body may have. That's the route's limit for the kind of body, or else
/// the closest middleware's limit, or else the default.
pub fn max_body(extensions: &http::Extensions, headers: &HeaderMap) -> Option<usize> {
    if BodyKind::of(headers) == BodyKind::Multipart {
        max_upload(extensions)
    } else {
        max_in_memory(extensions)
    }
}

pub(crate) fn max_upload(extensions: &http::Extensions) -> Option<usize> {
    closest(extensions, |limits| limits.upload)
        .unwrap_or(LimitUploads::DEFAULT)
        .0
}

/// The multiplier from a route's [`LimitBody`] to the cumulative key bytes a JSON body may
/// contain, each key counted with its parent prefix (20 MB at the default 2 MB body limit).
const JSON_KEY_BYTES_MULTIPLIER: usize = 10;

pub(crate) fn max_in_memory(extensions: &http::Extensions) -> Option<usize> {
    closest(extensions, |limits| limits.body)
        .unwrap_or(LimitBody::DEFAULT)
        .0
}

pub(crate) fn max_json_key_bytes(extensions: &http::Extensions) -> Option<usize> {
    max_in_memory(extensions).map(|limit| limit.saturating_mul(JSON_KEY_BYTES_MULTIPLIER))
}

/// The `413` for a body whose `Content-Length` is over its limit, checked once the request is
/// routed. A body sent without a length is instead held to its limit as it's read.
pub(crate) fn check_length(parts: &http::request::Parts) -> Result<(), Error> {
    let Some(length) = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<usize>().ok())
    else {
        return Ok(());
    };

    match max_body(&parts.extensions, &parts.headers) {
        Some(max) if length > max => Err(too_large(BodyKind::of(&parts.headers), max)),
        _ => Ok(()),
    }
}

/// The `413` for a body over its limit of `limit` bytes, naming the middleware that sets the limit.
pub(crate) fn too_large(kind: BodyKind, limit: usize) -> Error {
    let middleware = if kind == BodyKind::Multipart {
        "LimitUploads"
    } else {
        "LimitBody"
    };

    post_too_large(format!(
        "the request body is larger than its {} limit (`{middleware}`)",
        size(limit)
    ))
}

/// The `413` for a multipart form whose text fields are over the body limit of `limit` bytes.
pub(crate) fn text_fields_too_large(limit: usize) -> Error {
    post_too_large(format!(
        "the form's text fields are larger than their {} limit (`LimitBody`)",
        size(limit)
    ))
}

/// The `413` for a JSON body whose cumulative key bytes exceed `limit`.
pub(crate) fn json_keys_too_large(limit: usize) -> Error {
    post_too_large(format!(
        "the JSON body's keys add up to more than their {} limit (`LimitBody`)",
        size(limit)
    ))
}

/// A `413` with a short message for the user, and the broken limit as context for developers.
pub(crate) fn post_too_large(limit: String) -> Error {
    crate::abort_with(413, "The POST data is too large.").context(limit)
}

fn size(bytes: usize) -> String {
    const MEGABYTE: usize = 1024 * 1024;

    if bytes >= MEGABYTE && bytes.is_multiple_of(MEGABYTE) {
        format!("{} MB", bytes / MEGABYTE)
    } else {
        format!("{bytes}-byte")
    }
}

/// The limits closest to a request's route, known once the request is routed. They're kept apart
/// from the limits that middleware record as the request passes them, so a group's limit can't
/// replace the route's own limit before the group's middleware read the body.
#[derive(Debug, Clone, Copy)]
pub struct RouteLimits(pub(crate) Limits);

/// How long a route's handler may take to return its response.
///
/// The default is 30 seconds. When time runs out, Laravel drops the handler's future, responds
/// with `503 Service Unavailable`, and reports a [`TimedOut`] error. The timeout stops once the
/// handler returns, so a streamed response may keep streaming after the timeout. As with
/// [`LimitBody`], the timeout closest to the route wins.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::Timeout;
/// use laravel::time::ToSpan;
///
/// # async fn export() {}
/// # fn routes(route: &mut Router) {
/// route.get("/reports/export", export).middleware(Timeout::after(2.minutes()));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Timeout {
    pub(crate) const DEFAULT: Self = Self::exactly(Duration::from_secs(30));

    /// Time out after the given length of time, such as `2.minutes()`.
    #[must_use]
    pub fn after(duration: impl Into<ZonedDateTimeArithmetic>) -> Self {
        Self::exactly(crate::clock::exact_duration(duration))
    }

    const fn exactly(duration: Duration) -> Self {
        Self(Some(duration))
    }

    /// Never time out, such as for a long poll.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }
}

impl IntoMiddleware for Timeout {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of_limits::<Self>(Limits {
            timeout: Some(self),
            ..Limits::default()
        })
    }
}

/// The error that Laravel reports when a request takes longer than its [`Timeout`].
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub struct TimedOut {
    after: Duration,
}

impl TimedOut {
    /// How long the request was allowed to take.
    #[must_use]
    pub fn after(&self) -> ExactDuration {
        self.after.into()
    }
}

impl fmt::Display for TimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the request took longer than {:?} to handle", self.after)
    }
}

/// Enforces the request's limits around its route's handler without boxing the future on
/// requests that finish without suspending.
#[derive(Debug, Clone, Copy)]
pub struct Enforce;

impl<S> tower::Layer<S> for Enforce {
    type Service = EnforceService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        EnforceService { inner }
    }
}

#[derive(Debug, Clone)]
pub struct EnforceService<S> {
    inner: S,
}

pub struct EnforceFuture<F> {
    fut: F,
    after: Option<Duration>,
    sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
}

impl<F> fmt::Debug for EnforceFuture<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnforceFuture").finish_non_exhaustive()
    }
}

impl<F> Future for EnforceFuture<F>
where
    F: Future<Output = Result<HttpResponse, std::convert::Infallible>>,
{
    type Output = Result<HttpResponse, std::convert::Infallible>;

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        // SAFETY: `fut` is structurally pinned and never moved out of `self`.
        let this = unsafe { self.get_unchecked_mut() };
        match unsafe { std::pin::Pin::new_unchecked(&mut this.fut) }.poll(cx) {
            std::task::Poll::Ready(response) => std::task::Poll::Ready(response),
            std::task::Poll::Pending => {
                if let Some(after) = this.after {
                    let sleep = this.sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(after)));
                    if sleep.as_mut().poll(cx).is_ready() {
                        return std::task::Poll::Ready(Ok(Error::new(503, TimedOut { after }).into_response()));
                    }
                }
                std::task::Poll::Pending
            }
        }
    }
}

impl<S> tower::Service<HttpRequest> for EnforceService<S>
where
    S: tower::Service<HttpRequest, Response = HttpResponse, Error = std::convert::Infallible> + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = std::convert::Infallible;
    type Future = EnforceFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: HttpRequest) -> Self::Future {
        let timeout = closest(request.extensions(), |limits| limits.timeout).unwrap_or(Timeout::DEFAULT);
        let request = if http_body::Body::is_end_stream(request.body()) {
            request
        } else if let Some(max) = max_body(request.extensions(), request.headers()) {
            request.map(|body| Body::new(Limited::new(body, max)))
        } else {
            request
        };

        EnforceFuture {
            fut: self.inner.call(request),
            after: timeout.0,
            sleep: None,
        }
    }
}
