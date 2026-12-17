use std::borrow::Cow;
use std::convert::Infallible;

use axum::body::Body;
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::Serialize;

use super::Response;
use super::status::IntoStatusCode;

/// A value that a handler can return, such as a string, `Json`, a tuple with a status code or
/// headers, a view, a redirect, or a `laravel::Result` of any of these. `into_response` turns the
/// value into a [`Response`], and the cookie and header methods turn it into a `Response` as they
/// add to it.
///
/// ```
/// use laravel::http::{IntoResponse, Json, Response, StatusCode};
///
/// async fn status() -> Response {
///     Json(["ok"]).with_header("cache-control", "no-store")
/// }
///
/// fn queued() -> Response {
///     (StatusCode::ACCEPTED, "Queued").into_response()
/// }
/// ```
///
/// You may implement `IntoResponse` for a response type of your own:
///
/// ```
/// use laravel::http::{IntoResponse, Json, Response, StatusCode};
/// use serde::Serialize;
///
/// pub struct Accepted<T>(pub T);
///
/// impl<T: Serialize> IntoResponse for Accepted<T> {
///     fn into_response(self) -> Response {
///         (StatusCode::ACCEPTED, Json(self.0)).into_response()
///     }
/// }
/// ```
///
/// The framework's response types, such as [`Redirect`](super::Redirect) and
/// [`File`](super::File), have their own cookie and header methods, which return the same type
/// instead of a `Response`. [`laravel::prelude`](crate::prelude) exports this trait.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a response",
    label = "not a response",
    note = "return a response, such as a `String`, `Json<T>`, `View`, `Redirect`, or `laravel::Result<T>` of one, or implement `IntoResponse` for `{Self}`"
)]
pub trait IntoResponse: Sized {
    /// Turn this into a [`Response`].
    ///
    /// ```
    /// use laravel::http::{IntoResponse, StatusCode};
    ///
    /// let response = (StatusCode::ACCEPTED, "Queued").into_response();
    ///
    /// assert_eq!(response.status(), StatusCode::ACCEPTED);
    /// ```
    fn into_response(self) -> Response;

    /// Respond with another status, such as `201` or `StatusCode::CREATED`.
    ///
    /// ```
    /// use laravel::http::{IntoResponse, StatusCode};
    ///
    /// let response = "Database unavailable".with_status(503);
    ///
    /// assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    fn with_status(self, status: impl IntoStatusCode) -> Response {
        self.into_response().with_status(status)
    }

    /// Send a cookie with this response, replacing any cookie the response already sends with the
    /// same name, path, and domain.
    ///
    /// ```
    /// use laravel::http::{IntoResponse, Json};
    ///
    /// let response = Json(["ok"]).with_cookie(("theme", "dark"));
    /// ```
    #[track_caller]
    fn with_cookie(self, cookie: impl Into<laravel_core::cookie::Cookie>) -> Response {
        self.into_response().with_cookie(cookie)
    }

    /// Remove a browser cookie. Pass the cookie's name, or a
    /// [`Cookie`](laravel_core::cookie::Cookie) with the path and domain that set it.
    ///
    /// ```
    /// use laravel::http::IntoResponse;
    ///
    /// let response = "Signed out".without_cookie("remember");
    /// ```
    #[track_caller]
    fn without_cookie(self, cookie: impl Into<laravel_core::cookie::Removal>) -> Response {
        self.into_response().without_cookie(cookie)
    }

    /// Send a header with the response, replacing any header with the same name. A name or value
    /// that isn't a valid header makes the response a `500` error.
    #[track_caller]
    fn with_header<K, V>(self, name: K, value: V) -> Response
    where
        K: TryInto<HeaderName>,
        V: TryInto<HeaderValue>,
    {
        self.into_response().with_header(name, value)
    }

    /// Send several headers with the response, each replacing any header with the same name. A
    /// name or value that isn't a valid header makes the response a `500` error.
    #[track_caller]
    fn with_headers<K, V>(self, headers: impl IntoIterator<Item = (K, V)>) -> Response
    where
        K: TryInto<HeaderName>,
        V: TryInto<HeaderValue>,
    {
        self.into_response().with_headers(headers)
    }
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl<T: IntoResponse, E: IntoResponse> IntoResponse for Result<T, E> {
    fn into_response(self) -> Response {
        match self {
            Ok(response) => response.into_response(),
            Err(error) => error.into_response(),
        }
    }
}

fn from_axum(response: impl axum::response::IntoResponse) -> Response {
    Response::from_http(response.into_response())
}

/// Types that Axum turns into responses.
macro_rules! from_axum {
    ($($ty:ty),* $(,)?) => {
        $(
            impl IntoResponse for $ty {
                fn into_response(self) -> Response {
                    from_axum(self)
                }
            }
        )*
    };
}

from_axum!(
    (),
    StatusCode,
    HeaderMap,
    http::response::Parts,
    Body,
    &'static str,
    String,
    Box<str>,
    Cow<'static, str>,
    &'static [u8],
    Vec<u8>,
    Box<[u8]>,
    Cow<'static, [u8]>,
    Bytes,
    BytesMut,
    axum::response::Redirect,
    crate::Error,
);

#[cfg(feature = "inertia")]
from_axum!(::inertia::Response);

impl IntoResponse for Infallible {
    fn into_response(self) -> Response {
        match self {}
    }
}

impl<T: Serialize> IntoResponse for axum::Json<T> {
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<T: Serialize> IntoResponse for axum::Form<T> {
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<T> IntoResponse for axum::response::Html<T>
where
    axum::response::Html<T>: axum::response::IntoResponse,
{
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<B> IntoResponse for http::Response<B>
where
    http::Response<B>: axum::response::IntoResponse,
{
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<S> IntoResponse for axum::response::Sse<S>
where
    axum::response::Sse<S>: axum::response::IntoResponse,
{
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<const N: usize> IntoResponse for [u8; N] {
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<const N: usize> IntoResponse for &'static [u8; N] {
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

impl<K, V, const N: usize> IntoResponse for [(K, V); N]
where
    [(K, V); N]: axum::response::IntoResponse,
{
    fn into_response(self) -> Response {
        from_axum(self)
    }
}

/// Tuples that add a status code, headers, or other parts to a response, such as
/// `(StatusCode::CREATED, Json(user))`. The parts come first, in the order Axum takes them, and
/// the last element is any [`IntoResponse`].
macro_rules! tuple {
    ($($part:ident),*) => {
        impl<$($part,)* R> IntoResponse for ($($part,)* R,)
        where
            R: IntoResponse,
            ($($part,)* axum::response::Response,): axum::response::IntoResponse,
        {
            #[expect(non_snake_case, reason = "the parts are named after their type parameters")]
            fn into_response(self) -> Response {
                let ($($part,)* response,) = self;
                from_axum(($($part,)* response.into_response().into_http(),))
            }
        }
    };
}

impl<R: IntoResponse> IntoResponse for (R,) {
    fn into_response(self) -> Response {
        self.0.into_response()
    }
}

tuple!(T1);
tuple!(T1, T2);
tuple!(T1, T2, T3);
tuple!(T1, T2, T3, T4);
tuple!(T1, T2, T3, T4, T5);
tuple!(T1, T2, T3, T4, T5, T6);
tuple!(T1, T2, T3, T4, T5, T6, T7);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15);
tuple!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, T16);
