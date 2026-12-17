//! The items behind `laravel::url`. The `laravel-rust` package re-exports them and documents the module.

#[doc(inline)]
pub use crate::__route as route;
pub use crate::routing::signed::{
    InvalidSignature, sign_relative, signed_relative_route, signed_route, temporary_signed_relative_route,
    temporary_signed_route,
};
#[doc(hidden)]
pub use crate::routing::url::__private;
pub use crate::routing::url::{RouteParam, RouteParams, route, to, vendor_asset};

/// Build the absolute URL of a route from its handler and optional parameters.
///
/// Pass the handler alone when the route has no parameters, positional arguments in order, or
/// named `key = value` pairs (where extra keys become query parameters). Named arguments may mix
/// models, numbers, and strings in the same call, and may use string literals for keys that aren't
/// Rust identifiers, such as `"utm-source" = "news"`.
///
/// Returns `laravel::Result<String>`, as [`url::route`](crate::url::route) does.
///
/// ```no_run
/// # mod dashboard { pub async fn show() {} }
/// # mod posts { pub async fn show() {} }
/// # mod comments { pub async fn show() {} }
/// # fn example() -> laravel::Result<()> {
/// use laravel::prelude::*;
///
/// let home = route!(dashboard::show)?;
/// let post = route!(posts::show, 42)?;
/// let comment = route!(comments::show, 42, 7)?;
/// let filtered = route!(posts::show, post = 42, tab = "comments")?;
/// # let _ = (home, post, comment, filtered);
/// # Ok(())
/// # }
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __route {
    (@key $key:ident) => {
        $crate::url::__private::name(::std::stringify!($key))
    };
    (@key $key:literal) => {
        $key
    };
    (@params) => {
        ()
    };
    (@params $($key:tt = $value:expr),+ $(,)?) => {
        $crate::url::__private::named(::std::vec![
            $(($crate::__route!(@key $key), $crate::url::__private::box_param($value))),+
        ])
    };
    (@params $param:expr $(,)?) => {
        $param
    };
    (@params $($param:expr),+ $(,)?) => {
        $crate::url::__private::positional(::std::vec![
            $($crate::url::__private::box_param($param)),+
        ])
    };
    ($handler:expr $(,)?) => {
        $crate::url::route($handler, ())
    };
    ($handler:expr, $($params:tt)+) => {
        $crate::url::route($handler, $crate::__route!(@params $($params)+))
    };
}

/// Build a [`Redirect`](crate::http::Redirect) to a route from its handler and optional parameters.
///
/// Accepts the same forms as [`route!`](crate::url::route!): a handler alone for parameterless
/// routes, positional arguments in order, or named `key = value` pairs (where extra keys become
/// query parameters). Chain any [`Redirect`](crate::http::Redirect) method onto the result, such as
/// `.with(...)` or `.with_fragment(...)`.
///
/// ```no_run
/// # mod dashboard { pub async fn show() {} }
/// # mod posts { pub async fn show() {} }
/// use laravel::prelude::*;
///
/// async fn store() -> Redirect {
///     redirect!(posts::show, 42)
///         .with("status", "Post published!")
///         .with_fragment("comments")
/// }
///
/// async fn cancel() -> Redirect {
///     redirect!(dashboard::show)
/// }
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __redirect {
    ($handler:expr $(,)?) => {
        $crate::http::Redirect::route($handler, ())
    };
    ($handler:expr, $($params:tt)+) => {
        $crate::http::Redirect::route($handler, $crate::__route!(@params $($params)+))
    };
}
