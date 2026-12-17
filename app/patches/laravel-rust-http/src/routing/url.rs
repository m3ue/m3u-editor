use std::fmt::Write;

use super::handler::{HandlerId, RouteHandler};
use crate::context::{Context, Internals};
use crate::error::Result;

/// The absolute URL of the route a handler handles.
///
/// The parameters fill the domain's placeholders first, then the path's. Pass a single value, a
/// tuple of values in order, or `[("name", value)]` pairs. Named parameters that aren't in the
/// domain or the URI become the query string. You may leave out trailing optional parameters, and
/// a `None` leaves out its parameter, but you can't skip an optional segment in the middle. Each
/// value is percent-encoded.
///
/// A route with a domain takes the URL's host from its domain. Laravel never takes its domain
/// parameters from the current request, so always pass them, and each must be a single host
/// label. The scheme and port come from the current request, or from `APP_URL` outside a
/// request.
///
/// ```no_run
/// # mod users { pub async fn index() {} pub async fn show() {} }
/// # mod comments { pub async fn show() {} }
/// # fn handler() -> laravel::Result<()> {
/// // http://localhost/users/1...
/// let user = laravel::url::route(users::show, 1)?;
///
/// // http://localhost/posts/1/comments/2...
/// let comment = laravel::url::route(comments::show, (1, 2))?;
///
/// // http://localhost/users?page=2...
/// let second_page = laravel::url::route(users::index, [("page", 2)])?;
/// # Ok(())
/// # }
/// ```
///
/// Links follow a route when its URI changes, and renaming or removing the route's handler is a
/// compile error.
///
/// # Errors
///
/// Fails with a `500` when the handler handles no route, or handles routes with different URIs or
/// domains. It also fails when a required parameter is missing or empty, when an optional
/// parameter has a value but an optional parameter before it doesn't, or when there are more
/// positional parameters than placeholders.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Result<String>
where
    H: RouteHandler<T>,
{
    route_to(HandlerId::of(handler), parameters)
}

#[track_caller]
pub fn route_to(handler: HandlerId, parameters: impl RouteParams) -> Result<String> {
    let context = Context::expect("laravel::url::route()");
    let destination = context.part::<crate::routing::RouteTable>().destination(
        handler,
        parameters.into_params(),
        context.origin(),
    )?;

    Ok(destination.url())
}

/// The absolute URL of a path. For example, `to("/about")` returns `http://localhost/about`.
///
/// The URL starts with the current request's scheme and host, or with `APP_URL` outside a
/// request. A query string is kept. A full URL, such as `https://laravel.com` or
/// `mailto:taylor@laravel.com`, comes back unchanged. Slashes at either end of the path are
/// trimmed, so `to("/")` returns `http://localhost`.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
#[must_use]
pub fn to(path: &str) -> String {
    let context = Context::expect("laravel::url::to()");

    laravel_core::http::url::join(context.origin(), path)
}

/// The URL of a package's asset that was registered with
/// [`Routing::assets`](crate::routing::Routing::assets). For example,
/// `vendor_asset("inspire", "inspire.css")` returns
/// `http://localhost/vendor/inspire/inspire.css?id=3f9a…`.
///
/// The `id` is a hash of the file, so the URL changes when the file does, and browsers may cache
/// the URL indefinitely. The URL of an asset that isn't registered has no `id`.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
#[must_use]
pub fn vendor_asset(namespace: &str, path: &str) -> String {
    let context = Context::expect("laravel::url::vendor_asset()");
    let url = format!(
        "{}/vendor/{namespace}/{}",
        context.origin(),
        path.trim_start_matches('/')
    );

    match context
        .part::<crate::routing::assets::Assets>()
        .hash(namespace, path.trim_start_matches('/'))
    {
        Some(hash) => format!("{url}?id={hash}"),
        None => url,
    }
}

/// A value that can fill a route parameter.
///
/// You may implement it for your own types, such as models, to pass them directly, as in
/// `route(users::show, &user)`.
pub trait RouteParam {
    /// The value as it appears in the URL, before encoding.
    fn to_route_param(&self) -> String;

    /// The value for a placeholder, which may name a field, as `{post:slug}` does. For a model,
    /// the value is that field. For other values, it's the value itself. An error explains why the
    /// value can't fill the placeholder.
    #[doc(hidden)]
    fn __to_route_field(&self, _field: Option<&str>) -> std::result::Result<String, String> {
        Ok(self.to_route_param())
    }
}

macro_rules! display_route_param {
    ($($type:ty),*) => {
        $(impl RouteParam for $type {
            fn to_route_param(&self) -> String {
                self.to_string()
            }
        })*
    };
}

display_route_param!(
    str, String, u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
);
display_route_param!(uuid::Uuid, crate::str::Ulid);

impl<T: RouteParam + ?Sized> RouteParam for &T {
    fn to_route_param(&self) -> String {
        (**self).to_route_param()
    }

    fn __to_route_field(&self, field: Option<&str>) -> std::result::Result<String, String> {
        (**self).__to_route_field(field)
    }
}

/// `None` leaves out an optional parameter, as an empty value does.
impl<T: RouteParam> RouteParam for Option<T> {
    fn to_route_param(&self) -> String {
        self.as_ref().map(T::to_route_param).unwrap_or_default()
    }

    fn __to_route_field(&self, field: Option<&str>) -> std::result::Result<String, String> {
        self.as_ref()
            .map_or_else(|| Ok(String::new()), |value| value.__to_route_field(field))
    }
}

/// A route parameter's value, kept until the route's placeholder says which of a model's fields
/// fills it, as `{post:slug}` does.
pub(crate) type Param<'a> = Box<dyn RouteParam + 'a>;

/// Route parameters by position and by name, built from a [`RouteParams`] value.
#[derive(Default)]
pub struct Params<'a> {
    pub(crate) positional: Vec<Param<'a>>,
    pub(crate) named: Vec<(String, Param<'a>)>,
}

impl std::fmt::Debug for Params<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let positional: Vec<_> = self.positional.iter().map(|value| value.to_route_param()).collect();
        let named: Vec<_> = self
            .named
            .iter()
            .map(|(name, value)| (name, value.to_route_param()))
            .collect();
        f.debug_struct("Params")
            .field("positional", &positional)
            .field("named", &named)
            .finish()
    }
}

impl<'a> Params<'a> {
    pub(super) fn take(&mut self, name: &str) -> Option<Param<'a>> {
        match self.named.iter().position(|(key, _)| key == name) {
            Some(index) => Some(self.named.remove(index).1),
            None if !self.positional.is_empty() => Some(self.positional.remove(0)),
            None => None,
        }
    }
}

/// Values for a route's parameters: `()`, a single [`RouteParam`], a tuple of two to four
/// parameters in order, or an array or vector of `(name, value)` pairs.
pub trait RouteParams {
    #[doc(hidden)]
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a;
}

impl RouteParams for () {
    fn into_params<'a>(self) -> Params<'a> {
        Params::default()
    }
}

impl RouteParams for Params<'_> {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        self
    }
}

impl<T: RouteParam> RouteParams for T {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        Params {
            positional: vec![Box::new(self)],
            named: Vec::new(),
        }
    }
}

macro_rules! tuple_route_params {
    ($($name:ident),+) => {
        impl<$($name: RouteParam),+> RouteParams for ($($name,)+) {
            #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
            fn into_params<'a>(self) -> Params<'a> where Self: 'a {
                let ($($name,)+) = self;
                Params { positional: vec![$(Box::new($name)),+], named: Vec::new() }
            }
        }
    };
}

tuple_route_params!(A, B);
tuple_route_params!(A, B, C);
tuple_route_params!(A, B, C, D);

impl<K: AsRef<str>, V: RouteParam, const N: usize> RouteParams for [(K, V); N] {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        named(self)
    }
}

impl<K: AsRef<str>, V: RouteParam> RouteParams for Vec<(K, V)> {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        named(self)
    }
}

impl<K: AsRef<str>, V: RouteParam, const N: usize> RouteParams for &[(K, V); N] {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        self.as_slice().into_params()
    }
}

impl<K: AsRef<str>, V: RouteParam> RouteParams for &Vec<(K, V)> {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        self.as_slice().into_params()
    }
}

impl<K: AsRef<str>, V: RouteParam> RouteParams for &[(K, V)] {
    fn into_params<'a>(self) -> Params<'a>
    where
        Self: 'a,
    {
        named(self.iter().map(|(key, value)| (key, value)))
    }
}

fn named<'a, K: AsRef<str>, V: RouteParam + 'a>(pairs: impl IntoIterator<Item = (K, V)>) -> Params<'a> {
    Params {
        positional: Vec::new(),
        named: pairs
            .into_iter()
            .map(|(key, value)| (key.as_ref().to_owned(), Box::new(value) as Param<'a>))
            .collect(),
    }
}

/// Percent-encode each segment of a wildcard parameter's value, keeping its slashes.
pub(super) fn encode_path(path: &str) -> String {
    path.split('/').map(encode_segment).collect::<Vec<_>>().join("/")
}

pub fn encode_segment(segment: &str) -> String {
    // Clients resolve `.` and `..` segments away, so they'd leave the route...
    match segment {
        "." => return "%2E".to_owned(),
        ".." => return "%2E%2E".to_owned(),
        _ => {}
    }

    let mut encoded = String::with_capacity(segment.len());

    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }

    encoded
}

impl crate::http::Redirect {
    /// Redirect to the route a handler handles, with parameters as [`route`] takes them.
    ///
    /// When the URL can't be built, such as when the handler handles no route or a parameter is
    /// missing, the response is that error instead. The error handler reports and renders the
    /// error as it does an error returned with `?`.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        Self::to_built(route(handler, parameters))
    }
}

#[doc(hidden)]
pub mod __private {
    use super::{Param, Params, RouteParam};

    /// A parameter name from an identifier, without the `r#` of a raw one.
    #[must_use]
    pub fn name(identifier: &str) -> &str {
        identifier.strip_prefix("r#").unwrap_or(identifier)
    }

    #[must_use]
    pub fn positional<'a>(values: Vec<Param<'a>>) -> Params<'a> {
        Params {
            positional: values,
            named: Vec::new(),
        }
    }

    #[must_use]
    pub fn named<'a>(pairs: Vec<(&str, Param<'a>)>) -> Params<'a> {
        Params {
            positional: Vec::new(),
            named: pairs.into_iter().map(|(key, value)| (key.to_owned(), value)).collect(),
        }
    }

    #[must_use]
    pub fn box_param<'a, T: RouteParam + 'a>(value: T) -> Param<'a> {
        Box::new(value)
    }
}
