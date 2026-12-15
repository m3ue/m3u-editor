use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use http::{Method, StatusCode};

use super::{AuthCache, INTENDED, Registry, RequestGuard, RequestUser};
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
    /// Other requests get the response that [`Authenticate`] gives a guest. The middleware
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
    /// #     async fn user(&self, _: &laravel::http::Request) -> laravel::Result<Option<User>> { Ok(None) }
    /// # }
    /// # async fn index() {}
    /// use laravel::auth::Authenticate;
    ///
    /// # fn routes(route: &mut Router) {
    /// route.get("/orders", index).middleware(Authenticate::via::<ApiKeys>());
    /// # }
    /// ```
    #[must_use]
    pub fn via<G: RequestGuard>() -> AuthenticateVia<G> {
        AuthenticateVia(PhantomData)
    }
}

/// Lets through only requests that a [`RequestGuard`] authenticates. See [`Authenticate::via`].
pub struct AuthenticateVia<G>(PhantomData<fn() -> G>);

impl<G> fmt::Debug for AuthenticateVia<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AuthenticateVia")
            .field(&std::any::type_name::<G>())
            .finish()
    }
}

impl<G: RequestGuard> Middleware for AuthenticateVia<G> {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if request.extension::<RequestUser<G::User>>().is_none() {
            let guard = super::services(&request.parts().extensions)?.resolve::<G>().await?;
            let Some(user) = guard.user(&request).await? else {
                return Err(unauthenticated());
            };

            if let Some(cache) = AuthCache::of(&request.parts().extensions) {
                cache.forget::<G::User>();
            }
            RequestUser::insert(request.extensions_mut(), user);
        }

        Ok(next.run(request).await)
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
