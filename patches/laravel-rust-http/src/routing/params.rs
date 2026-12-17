use std::ops::{Deref, DerefMut};

use axum::extract::FromRequestParts;
use http::request::Parts;
use serde::de::DeserializeOwned;

use super::CurrentRoute;
use super::params_de::Parameters;
use crate::error::ErrorInternals as _;
use crate::error::{Error, abort};

/// A handler argument that parses the route's domain and path parameters into `T`.
///
/// `T` may be one value, a tuple in parameter order, or a deserializable struct whose fields name
/// the parameters. Optional parameters may be `Option` fields or `Option` tuple elements, which are
/// `None` when the request leaves the parameter out.
///
/// ```
/// use laravel::routing::Params;
///
/// pub async fn show(Params(id): Params<u64>) -> String {
///     format!("User {id}")
/// }
///
/// pub async fn show_comment(Params((post, comment)): Params<(u64, u64)>) -> String {
///     format!("Comment {comment} on post {post}")
/// }
///
/// // For `/archive/{year}/{month?}`...
/// pub async fn archive(Params((year, month)): Params<(u16, Option<u8>)>) -> String {
///     format!("Archive for {year}, month {month:?}")
/// }
/// ```
///
/// In a tuple, domain parameters come before path parameters.
///
/// A parameter that doesn't parse, such as `/users/taylor` for a `u64`, responds with a `404`,
/// because there's no such page. Parameters that don't fit `T` at all are a mistake in the route,
/// so they respond with a `500`. That happens when the route has two parameters for one value, a
/// struct field has no matching parameter, or a parameter is absent for a tuple element that
/// isn't an `Option`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Params<T>(pub T);

impl<T, S> FromRequestParts<S> for Params<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        CurrentRoute::with_from_parts(parts, |route| {
            parse(route.params(), |error| {
                format!("the route's parameters don't fit the handler's `Params`: {error}")
            })
            .map(Self)
        })
        .ok_or_else(|| crate::error::fail("`Params` can only be extracted for a route's handler"))?
    }
}

/// Parse route parameters into `T`. Parameters that don't fit `T` at all are a mistake in the code,
/// so they fail with a `500` and `describe`'s message.
///
/// # Errors
///
/// Fails with a `404` when a parameter value can't be parsed, or with a `500` when `T` doesn't
/// match the route parameters.
#[track_caller]
pub fn parse<T: DeserializeOwned>(
    params: &[(String, String)],
    describe: impl FnOnce(&dyn std::fmt::Display) -> String,
) -> Result<T, Error> {
    let caller = std::panic::Location::caller();
    T::deserialize(Parameters(params)).map_err(|error| {
        if error.programmer_error {
            crate::error::fail(describe(&error)).at(caller)
        } else {
            abort(404)
        }
    })
}

impl<T> Deref for Params<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Params<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
