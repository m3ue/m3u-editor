//! Who may use each route. Every route is registered inside [`closed`], which refuses everyone, and
//! opens by saying who it's for ([`OpenTo::open_to`]), so one added without that answers a 403
//! rather than whoever asks. The signed-in pages open to a section, to admins or to any user
//! (`handlers::ui::gate`), the rest to one of the kinds here.
//!
//! [`signed`] and [`proxy`] check the request themselves. The others say what the handler checks:
//! it finds the playlist a login or an address is for, and `tests/suite/access_matrix.rs` calls
//! each as every kind of login. `tests/suite/route_access.rs` lists the routes open to anyone.

use laravel::http::{IntoMiddleware, MiddlewareGroup, Next, middleware};
use laravel::prelude::*;
use laravel::routing::{Route, RouteGroup};

use super::exceptions;
use super::handlers::proxy_callback::{self, Callback};

/// Who a route is for: only this module and the UI's `gate` make one.
pub struct Access(MiddlewareGroup);

impl Access {
    pub(in crate::http) fn by(check: impl IntoMiddleware) -> Self {
        Self(check.into_group())
    }
}

/// Opens [`closed`] routes to those who may use them.
pub trait OpenTo {
    type Opened<'a>
    where
        Self: 'a;

    fn open_to(&mut self, access: Access) -> Self::Opened<'_>;
}

impl OpenTo for Router {
    type Opened<'a> = RouteGroup<'a>;

    fn open_to(&mut self, access: Access) -> RouteGroup<'_> {
        self.without_middleware::<refuse>().middleware(access.0)
    }
}

impl OpenTo for Route {
    type Opened<'a> = &'a mut Self;

    fn open_to(&mut self, access: Access) -> &mut Self {
        self.without_middleware::<refuse>().middleware(access.0)
    }
}

/// A group whose routes refuse everyone until they're opened.
pub fn closed(route: &mut Router) -> RouteGroup<'_> {
    route.middleware(refuse)
}

#[middleware]
async fn refuse(request: Request, _next: Next) -> laravel::Result<Response> {
    let route = request.current_route().map(|route| route.uri().to_owned());
    tracing::error!(route, "Refused: the route doesn't say who may use it (`open_to`)");
    Err(laravel::abort(403))
}

/// Anyone: what it answers is public, or starts a sign-in.
pub fn public() -> Access {
    Access::by(for_anyone)
}

/// Whoever has the address: a playlist's, guide's or network's UUID, or a short link's key.
pub fn address() -> Access {
    Access::by(for_an_address)
}

/// A playlist's login, in the address, the query or a header (or a token made for one).
pub fn login() -> Access {
    Access::by(for_a_login)
}

/// A user's API token.
pub fn token() -> Access {
    Access::by(for_a_token)
}

/// An address the editor signed, which this checks. `ignoring` names the query parameters a player
/// may add to it.
pub fn signed(ignoring: &'static [&'static str]) -> Access {
    Access::by(for_a_signed_address(ignoring))
}

/// The M3U Proxy, by its own token, which this checks (with the callback's rate limit).
pub fn proxy(callback: Callback) -> Access {
    Access::by(for_the_proxy(callback))
}

#[middleware]
async fn for_anyone(request: Request, next: Next) -> Response {
    next.run(request).await
}

#[middleware]
async fn for_an_address(request: Request, next: Next) -> Response {
    next.run(request).await
}

#[middleware]
async fn for_a_login(request: Request, next: Next) -> Response {
    next.run(request).await
}

#[middleware]
async fn for_a_token(request: Request, next: Next) -> Response {
    next.run(request).await
}

#[middleware]
async fn for_a_signed_address(request: Request, next: Next, ignoring: &'static [&'static str]) -> Response {
    let ignoring: Vec<String> = ignoring.iter().map(|name| (*name).to_owned()).collect();
    if request.validate_relative_signature(&ignoring).is_err() {
        return exceptions::invalid_signature(&request);
    }
    next.run(request).await
}

#[middleware]
async fn for_the_proxy(request: Request, next: Next, callback: Callback) -> Response {
    match proxy_callback::refusal(&request, callback).await {
        Some(response) => response,
        None => next.run(request).await,
    }
}
