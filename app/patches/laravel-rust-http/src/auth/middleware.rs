use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use http::{Method, StatusCode};

use super::{Auth, AuthCache, Authenticatable, INTENDED, Registry, RequestGuard, RequestUser};
use crate::error::{Error, Result};
use crate::http::{Middleware, Next, Redirect, Request, Response};
use crate::routing::url::route_to;

/// Middleware that lets through only users the session guard logged in.
///
/// It sends a guest to the handler marked [`#[laravel::auth::page(login)]`](macro@super::page). For a `GET`
/// request, the session remembers the page for [`Redirect::intended`]. A request that expects
/// JSON, or any request in an application without a login page, gets a `401` instead.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn show() {}
/// use laravel::auth::Authenticate;
///
/// # fn routes(route: &mut Router) {
/// route.get("/dashboard", show).middleware(Authenticate);
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Authenticate;

impl Middleware for Authenticate {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        if registry.guard()?.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        Err(unauthenticated())
    }
}

/// A guest where a logged-in user is needed. The error handler sends a browser to the login
/// page, remembering a `GET` request's page for [`Redirect::intended`]. A request that expects
/// JSON, or an application without a login page, gets a `401`.
#[derive(Debug, thiserror::Error)]
#[error("Unauthenticated.")]
struct Unauthenticated;

/// The error that rejects a guest.
#[track_caller]
pub fn unauthenticated() -> Error {
    Error::new(401, Unauthenticated)
}

/// Marks a redirect that [`redirect_guest`] built for an unauthenticated request, so broadcast
/// channel authorization can turn it into a `403 Forbidden`.
#[derive(Clone, Copy)]
pub(crate) struct GuestRejected;

/// The built-in rendering of a rejected guest that a browser sent: a redirect to the login page.
pub(crate) fn redirect_guest(
    error: &Error,
    request: &Request,
    _status: StatusCode,
) -> Option<axum::response::Response> {
    error.downcast_ref::<Unauthenticated>()?;
    if request.expects_json() {
        return None;
    }
    let login = super::services(&request.parts().extensions)
        .ok()?
        .built::<Registry>()?
        .pages
        .login?;

    remember_intended(request);
    let redirect = route_to(login.handler, ()).map(Redirect::to);

    let mut response = crate::http::IntoResponse::into_response(redirect).into_http();
    response.extensions_mut().insert(GuestRejected);

    Some(response)
}

/// Remembers a `GET` request's page for [`Redirect::intended`]. A route without a session, such as
/// a route outside the `web` group that a [`RequestGuard`] protects, still redirects the guest,
/// but the guest lands on the default page after logging in.
fn remember_intended(request: &Request) {
    if *request.method() == Method::GET
        && let Ok(session) = request.session()
    {
        session.put(INTENDED, request.full_url());
    }
}

impl Authenticate {
    /// Lets through only requests that a [`RequestGuard`] authenticates, such as by an API key.
    /// If the guard returns `Ok(None)`, the request gets the response that [`Authenticate`]
    /// gives a guest by default. Errors from the guard reject the request directly. The middleware
    /// resolves the guard from the container, so register the guard as a service, such as with
    /// `#[singleton]`. On these routes, [`Auth`](super::Auth) returns the user that the guard
    /// found.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, RequestGuard};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiKeys;
    /// # impl RequestGuard for ApiKeys {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn index() {}
    /// use laravel::auth::Authenticate;
    ///
    /// # fn routes(route: &mut Router) {
    /// route.get("/orders", index).middleware(Authenticate::via::<ApiKeys>());
    /// # }
    /// ```
    pub const fn via<G: RequestGuard>() -> AuthenticateVia<G> {
        AuthenticateVia {
            guard: PhantomData,
            fallbacks: Vec::new(),
            session: false,
            optional: false,
        }
    }
}

type TryGuard<U> = fn(&mut Request) -> BoxFuture<'_, Result<Option<U>>>;

#[derive(Clone)]
struct FallbackGuard<U> {
    name: &'static str,
    authenticate: TryGuard<U>,
}

/// Lets through requests that a [`RequestGuard`] authenticates. See [`Authenticate::via`].
///
/// By default, requests that the guard doesn't authenticate are rejected. Chain [`or`](Self::or)
/// to try additional request guards in order, [`or_session`](Self::or_session) to fall back to the
/// session guard, and [`optional`](Self::optional) to let unauthenticated requests continue as
/// guests.
#[must_use = "authentication middleware does nothing unless it's added to a route or group"]
pub struct AuthenticateVia<G: RequestGuard> {
    guard: PhantomData<fn() -> G>,
    fallbacks: Vec<FallbackGuard<G::User>>,
    session: bool,
    optional: bool,
}

impl<G: RequestGuard> AuthenticateVia<G> {
    /// Try another [`RequestGuard`] when earlier guards don't authenticate the request.
    ///
    /// Guards run in the order you chain them, and the first one that returns a user wins. Every
    /// guard in the chain must authenticate the same user type.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiTokens;
    /// # impl RequestGuard for ApiTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # struct DeviceTokens;
    /// # impl RequestGuard for DeviceTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn index() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/items", index)
    ///     .middleware(Authenticate::via::<ApiTokens>().or::<DeviceTokens>());
    /// # }
    /// ```
    ///
    /// Guards that authenticate different user types don't compile together:
    ///
    /// ```compile_fail,E0271
    /// # use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # #[derive(Clone)] struct Admin;
    /// # impl Authenticatable for Admin {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiTokens;
    /// # impl RequestGuard for ApiTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # struct AdminTokens;
    /// # impl RequestGuard for AdminTokens {
    /// #     type User = Admin;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<Admin>> { Ok(None) }
    /// # }
    /// let _ = Authenticate::via::<ApiTokens>().or::<AdminTokens>();
    /// ```
    pub fn or<G2: RequestGuard<User = G::User>>(mut self) -> Self {
        self.fallbacks.push(FallbackGuard {
            name: std::any::type_name::<G2>(),
            authenticate: |request| Box::pin(run_guard::<G2>(request)),
        });
        self
    }

    /// Fall back to the session guard for `G::User` when the request guards don't authenticate the
    /// request.
    ///
    /// Use this on routes that have a session (such as in the `web` group or with
    /// [`StartSession`](crate::session::StartSession)) and accept either a request credential or a
    /// browser session cookie. If no guard authenticates the request, it receives the same `401`
    /// or login redirect as [`Authenticate`] unless [`optional`](Self::optional) is also chained.
    ///
    /// Fails with a `500` when the route has no session or when no session guard is registered for
    /// `G::User`.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiTokens;
    /// # impl RequestGuard for ApiTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn me() {}
    /// # fn routes(route: &mut Router) {
    /// route.get("/me", me).middleware(Authenticate::via::<ApiTokens>().or_session());
    /// # }
    /// ```
    pub fn or_session(mut self) -> Self {
        self.session = true;
        self
    }

    /// Let the request continue as a guest when none of the configured guards authenticate it.
    ///
    /// Without [`or_session`](Self::or_session), an unauthenticated request stays a guest even on
    /// routes with a session. Chain both `.or_session().optional()` (in either order) to try the
    /// request guard, then the session guard, and still allow guests.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authenticatable, Authenticate, RequestGuard};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct ApiTokens;
    /// # impl RequestGuard for ApiTokens {
    /// #     type User = User;
    /// #     async fn user(&self, _: &mut laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn index() {}
    /// # fn routes(route: &mut Router) {
    /// route.get("/posts", index).middleware(Authenticate::via::<ApiTokens>().optional());
    /// # }
    /// ```
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    async fn authenticate(&self, request: &mut Request) -> Result<Option<G::User>> {
        if let Some(user) = run_guard::<G>(request).await? {
            return Ok(Some(user));
        }

        for fallback in &self.fallbacks {
            if let Some(user) = (fallback.authenticate)(request).await? {
                return Ok(Some(user));
            }
        }

        Ok(None)
    }
}

async fn run_guard<G: RequestGuard>(request: &mut Request) -> Result<Option<G::User>> {
    super::services(&request.parts().extensions)?
        .resolve::<G>()
        .await?
        .user(request)
        .await
}

impl<G: RequestGuard> Clone for AuthenticateVia<G> {
    fn clone(&self) -> Self {
        Self {
            guard: PhantomData,
            fallbacks: self.fallbacks.clone(),
            session: self.session,
            optional: self.optional,
        }
    }
}

impl<G: RequestGuard> fmt::Debug for AuthenticateVia<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guards: Vec<&'static str> = std::iter::once(std::any::type_name::<G>())
            .chain(self.fallbacks.iter().map(|fallback| fallback.name))
            .collect();
        f.debug_struct("AuthenticateVia")
            .field("guards", &guards)
            .field("session", &self.session)
            .field("optional", &self.optional)
            .finish()
    }
}

impl<G: RequestGuard> Middleware for AuthenticateVia<G> {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if self.session {
            if request.extension::<crate::session::Session>().is_none() {
                return Err(crate::error::fail(format!(
                    "`Authenticate::via::<{}>().or_session()` needs a session: move the route to the `web` group, \
                     add `StartSession`, or remove `.or_session()` on stateless routes",
                    std::any::type_name::<G>(),
                )));
            }
            registry(&request).await?.definition::<G::User>()?;
        }

        if !request
            .extension::<RequestUser<G::User>>()
            .is_some_and(|user| user.acting_as)
        {
            match self.authenticate(&mut request).await? {
                Some(user) => {
                    forget_cached::<G::User>(&request);
                    RequestUser::insert(request.extensions_mut(), user);
                }
                None if self.session => {
                    if RequestUser::<G::User>::clear(request.extensions_mut()) {
                        forget_cached::<G::User>(&request);
                    }
                    if !self.optional && !Auth::<G::User>::of(request.parts()).await?.check().await? {
                        return Err(unauthenticated());
                    }
                }
                None if self.optional => {
                    RequestUser::<G::User>::mark_guest(request.extensions_mut());
                    forget_cached::<G::User>(&request);
                }
                None => return Err(unauthenticated()),
            }
        }

        Ok(next.run(request).await)
    }
}

fn forget_cached<U: Authenticatable>(request: &Request) {
    if let Some(cache) = AuthCache::of(&request.parts().extensions) {
        cache.forget::<U>();
    }
}

/// Middleware that redirects users whom the session guard logged in to the handler marked
/// [`#[laravel::auth::page(home)]`](macro@super::page), or to `/` when no handler has that mark.
/// Use it on pages that only guests need, such as the login page.
#[derive(Debug, Clone, Copy, Default)]
pub struct RedirectIfAuthenticated;

impl Middleware for RedirectIfAuthenticated {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        if !registry.guard()?.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        let home = match registry.pages.home {
            Some(home) => route_to(home.handler, ())?,
            None => crate::url::to("/"),
        };

        Ok(Response::new(Redirect::to(home)))
    }
}

/// Middleware that lets through only users who have verified their email address. Users whose type doesn't
/// derive [`MustVerifyEmail`](trait@super::MustVerifyEmail) always get through.
///
/// It sends a user who hasn't verified their email to the handler marked
/// [`#[laravel::auth::page(verification_notice)]`](macro@super::page). For a `GET` request, the session
/// remembers the page for [`Redirect::intended`]. A request that expects JSON, or any request in
/// an application without a notice page, gets a `403` instead. A guest gets the response that
/// [`Authenticate`] gives one.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn show() {}
/// use laravel::auth::{Authenticate, RequireVerifiedEmail};
///
/// # fn routes(route: &mut Router) {
/// route.get("/billing", show).middleware(Authenticate).middleware(RequireVerifiedEmail);
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct RequireVerifiedEmail;

impl Middleware for RequireVerifiedEmail {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = registry(&request).await?;

        let notice = match registry.guard()?.email_verified(&request).await? {
            Some(true) => return Ok(next.run(request).await),
            None => return Err(unauthenticated()),
            Some(false) => registry.pages.verification_notice.filter(|_| !request.expects_json()),
        };
        let Some(notice) = notice else {
            return Err(crate::abort_with(403, "Your email address is not verified."));
        };

        remember_intended(&request);

        Ok(Response::new(Redirect::to(route_to(notice.handler, ())?)))
    }
}

async fn registry(request: &Request) -> Result<Arc<Registry>> {
    super::services(&request.parts().extensions)?
        .resolve::<Registry>()
        .await
}
