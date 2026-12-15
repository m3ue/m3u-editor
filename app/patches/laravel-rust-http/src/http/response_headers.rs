use std::borrow::Cow;
use std::panic::Location;

use http::{HeaderMap, HeaderName, HeaderValue, header};

use crate::context::Internals;
use crate::error::Error;
use crate::error::ErrorInternals as _;

/// Send a header in `target`, replacing any header with the same name. When the name or value
/// isn't a valid header, the response fails instead.
#[track_caller]
pub fn insert<K, V>(target: &mut impl HeaderTarget, name: K, value: V)
where
    K: TryInto<HeaderName>,
    V: TryInto<HeaderValue>,
{
    let Ok(name) = name.try_into() else {
        target.fail(invalid("a header name isn't valid".to_owned()));
        return;
    };
    let Ok(value) = value.try_into() else {
        target.fail(invalid(format!("the `{name}` header's value isn't valid")));
        return;
    };

    target.header_map().insert(name, value);
}

/// The `500` error for a header that can't be sent, with the location of the code that gave the
/// header.
#[track_caller]
pub(crate) fn invalid(message: String) -> Error {
    crate::error::fail(message).at(Location::caller())
}

/// Send `headers` in `target`, replacing any headers in `target` with the same names.
pub fn apply(target: &mut HeaderMap, headers: &HeaderMap) {
    for name in headers.keys() {
        target.remove(name);
    }
    for (name, value) in headers {
        target.append(name, value.clone());
    }
}

/// The headers a response type was given, and the first header that couldn't be sent. That
/// header fails the response, as data that a view can't serialize does.
#[derive(Debug, Clone, Default)]
pub struct PendingHeaders {
    map: HeaderMap,
    failure: Option<Error>,
}

impl PendingHeaders {
    #[track_caller]
    pub(crate) fn content_type(&mut self, content_type: &str) {
        match HeaderValue::from_str(content_type) {
            Ok(value) => {
                self.map.insert(header::CONTENT_TYPE, value);
            }
            Err(_) => self.fail(invalid(format!(
                "the content type `{content_type}` isn't a valid header"
            ))),
        }
    }

    pub(crate) fn finish(&self, mut response: crate::http::Response) -> crate::http::Response {
        if let Some(error) = &self.failure {
            return crate::http::IntoResponse::into_response(error.clone());
        }
        apply(response.headers_mut(), &self.map);
        response
    }
}

/// The headers of a response type, which the methods from [`header_methods`] write.
pub trait HeaderTarget {
    /// The headers to send.
    fn header_map(&mut self) -> &mut HeaderMap;

    /// Fail the response because a header couldn't be sent.
    fn fail(&mut self, failure: Error);
}

impl HeaderTarget for PendingHeaders {
    fn header_map(&mut self) -> &mut HeaderMap {
        &mut self.map
    }

    fn fail(&mut self, failure: Error) {
        self.failure.get_or_insert(failure);
    }
}

/// Add a cookie to the headers, replacing any cookie with the same name, path, and domain. The configured
/// defaults fill in the attributes that the cookie leaves unset.
#[track_caller]
pub(crate) fn attach(target: &mut impl HeaderTarget, cookie: laravel_core::cookie::Cookie) {
    let mut cookie = ::cookie::Cookie::from(cookie);
    let context = crate::context::Context::current();
    let config = context.as_ref().map_or_else(
        || Cow::Owned(crate::config::Config::default()),
        |context| Cow::Borrowed(context.config().as_ref()),
    );

    laravel_core::cookie::apply_defaults(&mut cookie, &config);

    let Some(value) = laravel_core::cookie::to_header(&cookie) else {
        target.fail(invalid(format!("the `{}` cookie isn't a valid header", cookie.name())));
        return;
    };

    let target_headers = target.header_map();
    let retained: Vec<_> = target_headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|value| {
            laravel_core::cookie::parse_set_cookie(value).is_none_or(|existing| {
                existing.name() != cookie.name()
                    || existing.path() != cookie.path()
                    || existing.domain() != cookie.domain()
            })
        })
        .cloned()
        .collect();

    target_headers.remove(header::SET_COOKIE);

    for value in retained {
        target_headers.append(header::SET_COOKIE, value);
    }

    target_headers.append(header::SET_COOKIE, value);
}

/// The cookie and header methods of a response type. The type is either [`Response`](super::Response)
/// itself, or a type that names its [`PendingHeaders`] field.
macro_rules! header_methods {
    ($($field:ident)?) => {
        /// Send a cookie with this response. A `(name, value)` pair uses the default attributes,
        /// and a [`Cookie`](crate::cookie::Cookie) sets its own. The cookie replaces any cookie
        /// that this response already sends with the same name, path, and domain.
        ///
        /// ```
        /// use laravel::http::{Redirect, Response};
        ///
        /// let response = Response::new("Saved").with_cookie(("theme", "dark"));
        /// let redirect = Redirect::to("/").with_cookie(("theme", "dark"));
        /// ```
        #[track_caller]
        pub fn with_cookie(mut self, cookie: impl Into<::laravel_core::cookie::Cookie>) -> Self {
            $crate::http::response_headers::attach(&mut self$(.$field)?, cookie.into());
            self
        }

        /// Remove a browser cookie by sending an expired cookie. A name uses the default path and
        /// domain. To match a custom path or domain, pass a [`Cookie`](crate::cookie::Cookie). The
        /// cookie values that the current request returns stay unchanged.
        ///
        /// ```
        /// use laravel::http::Response;
        /// use laravel::cookie::Cookie;
        ///
        /// let response = Response::new("Signed out")
        ///     .without_cookie("remember")
        ///     .without_cookie(Cookie::new("tour", "").path("/admin"));
        /// ```
        #[track_caller]
        pub fn without_cookie(mut self, cookie: impl Into<::laravel_core::cookie::Removal>) -> Self {
            $crate::http::response_headers::attach(&mut self$(.$field)?, cookie.into().into());
            self
        }

        /// Send a header with the response, replacing any header with the same name, including
        /// one the response would otherwise send:
        ///
        /// ```
        /// use laravel::view::{View, view};
        ///
        /// async fn report() -> View {
        ///     view("reports.show", ()).with_header("cache-control", "no-store")
        /// }
        /// ```
        ///
        /// A name or value that isn't a valid header turns the response into a `500` error when
        /// the response is sent.
        #[track_caller]
        pub fn with_header<K, V>(mut self, name: K, value: V) -> Self
        where
            K: TryInto<::http::HeaderName>,
            V: TryInto<::http::HeaderValue>,
        {
            $crate::http::response_headers::insert(&mut self$(.$field)?, name, value);
            self
        }

        /// Send several headers with the response, such as
        /// `.with_headers([("x-one", "1"), ("x-two", "2")])`. Each header replaces any header
        /// with the same name, so when the list holds a name twice, the last value wins.
        ///
        /// A name or value that isn't a valid header turns the response into a `500` error when
        /// the response is sent.
        #[track_caller]
        pub fn with_headers<K, V>(mut self, headers: impl IntoIterator<Item = (K, V)>) -> Self
        where
            K: TryInto<::http::HeaderName>,
            V: TryInto<::http::HeaderValue>,
        {
            for (name, value) in headers {
                $crate::http::response_headers::insert(&mut self$(.$field)?, name, value);
            }
            self
        }
    };
}

pub(crate) use header_methods;
