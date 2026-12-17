use std::fmt;
use std::ops::{Deref, DerefMut};

use axum::body::Body;
use axum::response::IntoResponse;
use http::{HeaderMap, HeaderName, header};
use serde::Serialize;

use super::file::PendingFile;
use super::flash::Flash;
use super::response_headers::{HeaderTarget, header_methods};
use super::status::IntoStatusCode;

/// An HTTP response. Anything a handler returns becomes one, and middleware get one from
/// `next.run(request)`.
///
/// ```
/// use laravel::http::{Response, StatusCode};
///
/// fn gone() -> Response {
///     Response::new("This page is gone.").with_status(StatusCode::GONE)
/// }
/// ```
///
/// `Response` dereferences to the `http` crate's response type, which Axum also uses, so its
/// methods such as `headers_mut()`, `status()`, and `extensions()` work here too.
#[derive(Default)]
#[must_use = "a response does nothing unless it's returned"]
pub struct Response(http::Response<Body>);

impl Response {
    /// A response from anything that implements [`IntoResponse`](super::IntoResponse), such as a
    /// string, a `(StatusCode, body)` tuple, or a view.
    pub fn new(response: impl super::IntoResponse) -> Self {
        response.into_response()
    }

    /// Wrap a response from the `http` crate, the type that Axum and tower use.
    pub const fn from_http(response: http::Response<Body>) -> Self {
        Self(response)
    }

    /// Unwrap into the `http` crate's response, the type that Axum and tower use.
    #[must_use]
    pub fn into_http(self) -> http::Response<Body> {
        self.0
    }

    header_methods!();

    /// Respond with another status, such as `201` or `StatusCode::CREATED`.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    pub fn with_status(mut self, status: impl IntoStatusCode) -> Self {
        *self.0.status_mut() = status.into_status_code();
        self
    }

    /// Replace the response's body while keeping its status, non-body headers (such as
    /// `Retry-After` and `Set-Cookie`), and extensions. Headers that describe the body itself
    /// (`Content-Type`, `Content-Length`, `Content-Encoding`, `Content-Range`,
    /// `Transfer-Encoding`, and `ETag`) come from `body` instead.
    ///
    /// ```
    /// use laravel::http::{Json, Response, StatusCode};
    /// use serde_json::json;
    ///
    /// let response = Response::new("Too Many Requests")
    ///     .with_status(StatusCode::TOO_MANY_REQUESTS)
    ///     .with_header("retry-after", "60")
    ///     .with_body(Json(json!({ "detail": "Slow down" })))
    ///     .with_header("content-type", "application/problem+json");
    ///
    /// assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    /// assert_eq!(response.headers().get("retry-after").unwrap(), "60");
    /// assert_eq!(response.headers().get("content-type").unwrap(), "application/problem+json");
    /// ```
    pub fn with_body(self, body: impl super::IntoResponse) -> Self {
        if self
            .0
            .extensions()
            .get::<laravel_core::errors::report::PendingError>()
            .is_some()
        {
            return self;
        }

        let replacement = body.into_response().into_http();
        if replacement
            .extensions()
            .get::<laravel_core::errors::report::PendingError>()
            .is_some()
        {
            return Self(replacement);
        }

        let (mut parts, _) = self.0.into_parts();
        let (replacement_parts, new_body) = replacement.into_parts();

        for name in &REPLACED_BODY_HEADERS {
            parts.headers.remove(name);
        }
        super::response_headers::apply(&mut parts.headers, &replacement_parts.headers);
        parts.extensions.remove::<PendingFile>();
        parts.extensions.extend(replacement_parts.extensions);

        Self(http::Response::from_parts(parts, new_body))
    }

    /// Flash data to the session for the next request, as [`Redirect::with`](super::Redirect::with)
    /// does. Use it for a response that leads to another page without being a redirect.
    ///
    /// Flashing needs the session that the `web` group starts. On other routes, the response drops
    /// the data and logs a warning.
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        self.0
            .extensions_mut()
            .get_or_insert_default::<Flash>()
            .push(key, value);
        self
    }
}

impl HeaderTarget for Response {
    fn header_map(&mut self) -> &mut HeaderMap {
        self.0.headers_mut()
    }

    fn fail(&mut self, failure: crate::Error) {
        self.0 = failure.into_response();
    }
}

impl Deref for Response {
    type Target = http::Response<Body>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Response {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl IntoResponse for Response {
    fn into_response(self) -> axum::response::Response {
        self.0
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

static REPLACED_BODY_HEADERS: [HeaderName; 6] = [
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::CONTENT_RANGE,
    header::TRANSFER_ENCODING,
    header::CONTENT_TYPE,
    header::ETAG,
];
