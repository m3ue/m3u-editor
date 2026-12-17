use serde::de::DeserializeOwned;

use super::pattern::{encode_text, needs_encoding};
use super::signed::InvalidSignature;
use super::{CurrentRoute, Group, RouteHandler, RouteModel, signed};
use crate::config::config_of;
use crate::error::ErrorInternals as _;
use crate::error::Result;
use crate::http::Request;
use crate::str::Str;

impl Request {
    /// Whether the client expects a JSON response. That's the case when the request is for a
    /// route in the `api` group, during live validation, when the client asked for JSON, or when it made an
    /// `XMLHttpRequest` that prefers no type in particular, such as with `Accept: */*`.
    pub fn expects_json(&self) -> bool {
        if self.is_precognitive()
            || self
                .current_route()
                .is_some_and(|route| route.group() == Some(Group::Api))
        {
            return true;
        }

        let accepts_anything = self
            .acceptable_types()
            .first()
            .is_none_or(|preferred| preferred == "*/*" || preferred == "*");
        let is_inertia = self.header("x-inertia").is_some();

        self.wants_json() || (self.ajax() && !is_inertia && accepts_anything)
    }

    /// The matched route, once the request has been routed. Returns `None` before routing, such as
    /// in global middleware, or when no route matched.
    ///
    /// ```
    /// # fn inspect(request: laravel::http::Request) {
    /// if let Some(route) = request.current_route() {
    ///     let uri = route.uri();
    ///     let domain = route.domain();
    ///     # let _ = (uri, domain);
    /// }
    /// # }
    /// ```
    pub fn current_route(&self) -> Option<&CurrentRoute> {
        if let Some(route) = self.extension::<CurrentRoute>() {
            return Some(route);
        }
        self.current_route_cache()
            .get_or_init(|| {
                use crate::context::Internals as _;
                crate::context::Context::with_current(|ctx| ctx.request()?.current_route().cloned()).flatten()
            })
            .as_deref()
            .and_then(|any| any.downcast_ref::<CurrentRoute>())
    }

    /// Whether the matched route's handler is the given handler, as in `route_is(users::show)`.
    /// Returns `false` before routing. To match several routes, match their paths with
    /// [`resembles`](Self::resembles).
    pub fn route_is<H, T>(&self, handler: H) -> bool
    where
        H: RouteHandler<T>,
    {
        self.current_route().is_some_and(|route| route.is(handler))
    }

    /// Whether the path matches a pattern, where `*` is a wildcard, as in
    /// `request.resembles("admin/*")`. Leading and trailing slashes don't matter.
    ///
    /// Write patterns as readable text, as you write route URIs: the pattern is percent-encoded as
    /// browsers encode a path, so `café/*` matches `/caf%C3%A9/menu`.
    pub fn resembles(&self, pattern: &str) -> bool {
        let path = self.path().trim_matches('/');
        let pattern = pattern.trim_matches('/');

        if pattern.bytes().any(needs_encoding) {
            path.resembles(&encode_text(pattern))
        } else {
            path.resembles(pattern)
        }
    }

    /// A domain or path parameter of the matched route, such as `user` in `/users/{user}`. Returns
    /// `None` when the parameter is absent or no route has matched.
    ///
    /// ```
    /// # fn inspect(request: laravel::http::Request) {
    /// let account = request.route("account");
    /// let user = request.route("user");
    /// # let _ = (account, user);
    /// # }
    /// ```
    pub fn route(&self, name: &str) -> Option<&str> {
        self.current_route()?.param(name)
    }

    /// A domain or path parameter of the matched route, parsed into a type, as
    /// [`Params`](crate::routing::Params) parses a handler's parameters.
    ///
    /// ```no_run
    /// # async fn rules(request: &laravel::http::Request) -> laravel::Result<()> {
    /// let team: i64 = request.route_as("team")?;
    /// let month: Option<u8> = request.route_as("month")?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Read an optional parameter as an `Option`, which is `None` when the parameter is absent.
    ///
    /// # Errors
    ///
    /// Fails with a `404` when the parameter doesn't parse, such as `/teams/laravel` for an `i64`,
    /// because the URL names no such page. Fails with a `500` when no route has matched, or when
    /// the route has no such parameter and `T` isn't an `Option`.
    #[track_caller]
    pub fn route_as<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        let caller = std::panic::Location::caller();
        let route = self.current_route().ok_or_else(|| {
            crate::error::fail(format!("can't read the `{name}` route parameter: no route has matched")).at(caller)
        })?;
        let param: Vec<(String, String)> = route.params().iter().filter(|(key, _)| key == name).cloned().collect();

        super::parse_params(&param, |error| {
            if param.is_empty() {
                format!("the route has no `{name}` parameter; read an optional parameter as an `Option`")
            } else {
                format!(
                    "the `{name}` route parameter doesn't fit `{}`: {error}",
                    std::any::type_name::<T>()
                )
            }
        })
    }

    /// Finds the record using [`RouteModel::PARAMETER`]. For `#[model]` types, the parameter
    /// is the struct's name in snake case, such as `{blog_post}` for `BlogPost`.
    /// Use [`model`](Self::model) to name a different parameter.
    ///
    /// ```no_run
    /// # use laravel::{http::Request, routing::RouteModel};
    /// # async fn example<Post: RouteModel>(request: &Request) -> laravel::Result<()> {
    /// let post: Post = request.bound().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`model`](Self::model) does for [`RouteModel::PARAMETER`].
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    pub async fn bound<T: RouteModel>(&self) -> Result<T> {
        self.model(T::PARAMETER).await
    }

    /// The record that a route parameter names, found with its
    /// [`RouteModel`](crate::routing::RouteModel) implementation:
    ///
    /// ```no_run
    /// # #[derive(Clone)] pub struct Post;
    /// # impl laravel::routing::RouteModel for Post {
    /// #     const PARAMETER: &'static str = "post";
    /// #     type Key = i64;
    /// #     async fn find(_: i64) -> laravel::Result<Option<Self>> { Ok(None) }
    /// # }
    /// # async fn authorize(request: &laravel::http::Request) -> laravel::Result<()> {
    /// let post: Post = request.model("post").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The request finds each record once, so a later `model` call or
    /// [`Bound`](crate::routing::Bound) argument for the same parameter gets a copy without another
    /// lookup.
    ///
    /// # Errors
    ///
    /// Fails with a `404` when the parameter doesn't parse as the key, or when no record has the
    /// key. Fails with a `500` when the route has no such parameter, and with the lookup's error
    /// when the record can't be looked up.
    ///
    /// # Panics
    ///
    /// Panics outside an application context, as [`laravel::once`](fn@crate::once) does.
    pub async fn model<T: RouteModel>(&self, name: &str) -> Result<T> {
        super::find_model(self.parts(), name).await
    }

    /// Whether the application [signed](crate::url::signed_route) the request's URL, and the
    /// signature hasn't expired.
    pub fn has_valid_signature(&self) -> bool {
        self.validate_signature(&[]).is_ok()
    }

    /// Whether the application [signed](crate::url::signed_relative_route) the request's path and
    /// query as a relative URL, whatever host it arrived on, and the signature hasn't expired:
    /// Laravel's `hasValidRelativeSignature()`.
    pub fn has_valid_relative_signature(&self) -> bool {
        self.validate_relative_signature(&[]).is_ok()
    }

    /// Checks the request's relative signature, as [`Self::has_valid_relative_signature`] does,
    /// while ignoring the named query parameters (Laravel's `hasValidRelativeSignatureWhileIgnoring()`).
    ///
    /// # Errors
    ///
    /// Says why the signature isn't valid.
    pub fn validate_relative_signature(&self, ignore: &[String]) -> std::result::Result<(), InvalidSignature> {
        signed::verify(
            &config_of(&self.parts().extensions).app,
            "",
            self.path(),
            self.uri().query(),
            ignore,
            crate::clock::system_now(),
        )
    }

    #[doc(hidden)]
    pub fn validate_signature(&self, ignore: &[String]) -> std::result::Result<(), InvalidSignature> {
        signed::verify(
            &config_of(&self.parts().extensions).app,
            &self.origin(),
            self.path(),
            self.uri().query(),
            ignore,
            crate::clock::system_now(),
        )
    }
}
