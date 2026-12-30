//! The items behind `laravel::http`. The `laravel-rust` package re-exports them and documents the module.

mod download;
pub(crate) mod file;
pub(crate) mod flash;
pub(crate) mod html;
#[doc(hidden)]
pub mod identity;
pub(crate) mod input;
mod into_response;
mod json;
pub mod middleware;
pub(crate) mod redirect;
#[doc(hidden)]
pub mod request;
#[doc(hidden)]
pub mod request_id;
mod response;
#[doc(hidden)]
pub mod response_headers;
pub mod sse;
pub use laravel_client::http::client;
pub(crate) use laravel_core::http::status;
mod streamed;
mod success;
pub(crate) mod upload;

pub use http::{HeaderMap, HeaderValue, Method, StatusCode, header};

pub use self::download::Download;
pub use self::file::File;
pub use self::into_response::IntoResponse;
pub use self::json::Json;
pub use self::middleware::pipeline::shared;
#[doc(hidden)]
pub use self::middleware::pipeline::{__MiddlewareResult, __extract};
pub use self::middleware::pipeline::{
    Around, AroundLayer, AroundService, ChainLayer, MiddlewareConfigInternals, MiddlewareGroupInternals, call_next,
};
pub use self::middleware::pipeline::{
    IntoMiddleware, Layer, Middleware, MiddlewareConfig, MiddlewareGroup, Next, layer,
};
pub use self::redirect::Redirect;
pub use self::request::Request;
pub use self::request_id::RequestId;
pub use self::response::Response;
pub use self::status::IntoStatusCode;
pub use self::streamed::{ClientGone, JsonStream, Sender, Streamed};
pub use self::success::{Created, NoContent};
pub use self::upload::{PendingStore, UploadedFile};
#[doc(inline)]
pub use crate::__redirect as redirect;
/// Turn an async function into middleware.
///
/// The function takes `request: Request` and `next: Next`. It returns a `Response`, or a
/// `laravel::Result<Response>` when it can fail, as [`Middleware::handle`] does.
///
/// The arguments before `request` are extracted from the request, as a handler's arguments are.
/// They may be [`Inject<T>`](crate::container::Inject) services,
/// [`Section<T>`](struct@crate::config::Section) config sections, route
/// [`Params<T>`](crate::routing::Params), or your own extractors. If an argument can't be
/// extracted, the function doesn't run, and the extractor's rejection becomes the response.
///
/// The attribute turns the function into a struct with the same name. You attach, remove, and
/// list that struct like any other middleware:
///
/// ```
/// use laravel::container::Inject;
/// use laravel::http::{Next, Request, Response, middleware};
/// use laravel::routing::Router;
///
/// pub struct Maintenance;
///
/// impl Maintenance {
///     fn is_down(&self) -> bool {
///         false
///     }
/// }
///
/// /// Respond with a `503` while the application is down for maintenance.
/// #[middleware]
/// pub async fn check_maintenance(
///     maintenance: Inject<Maintenance>,
///     request: Request,
///     next: Next,
/// ) -> laravel::Result<Response> {
///     laravel::abort_if(maintenance.is_down(), 503)?;
///
///     Ok(next.run(request).await)
/// }
///
/// fn routes(route: &mut Router) {
///     route.get("/", || async { "Hello" }).middleware(check_maintenance);
///     route.get("/up", || async { "Up" }).without_middleware::<check_maintenance>();
/// }
/// ```
///
/// The arguments after `next` are parameters that the route supplies. To attach the middleware,
/// call its name with the parameters in the order you declare them. The parameters become the
/// struct's fields, and each request gets a clone of them:
///
/// ```
/// use laravel::http::{Next, Request, Response, middleware};
/// use laravel::routing::Router;
///
/// #[derive(Clone, Copy, PartialEq)]
/// pub enum Role {
///     Editor,
///     Admin,
/// }
///
/// # fn role_of(_: &Request) -> Role { Role::Admin }
/// #[middleware]
/// pub async fn ensure_role(
///     request: Request,
///     next: Next,
///     role: Role,
/// ) -> laravel::Result<Response> {
///     laravel::abort_unless(role_of(&request) == role, 403)?;
///
///     Ok(next.run(request).await)
/// }
///
/// fn routes(route: &mut Router) {
///     route
///         .get("/drafts", || async { "Drafts" })
///         .middleware(ensure_role(Role::Editor));
///
///     route
///         .get("/settings", || async { "Settings" })
///         .middleware(ensure_role(Role::Admin));
/// }
/// ```
///
/// A function without a `next` argument isn't middleware, so it fails to compile:
///
/// ```compile_fail
/// #[laravel::http::middleware]
/// async fn invalid(request: laravel::http::Request) -> laravel::Result<laravel::http::Response> {
///     unimplemented!()
/// }
/// ```
pub use laravel_rust_http_macros::middleware;
