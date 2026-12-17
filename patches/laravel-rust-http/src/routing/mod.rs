//! The items behind `laravel::routing`. The `laravel-rust` package re-exports them and documents the
//! module.

#[doc(hidden)]
pub mod assets;
mod dispatch;
mod domain;
mod files;
mod handler;
mod middleware;
mod model;
mod params;
mod params_de;
mod pattern;
pub(crate) mod precognition;
mod redirect;
mod request;
mod resource;
mod router;
#[doc(hidden)]
pub mod signed;
#[doc(hidden)]
pub mod table;
#[doc(hidden)]
pub mod url;

pub use self::files::Routing;
#[doc(hidden)]
pub use self::handler::HandlerId;
pub use self::handler::{__debug, Handler, RouteHandler};
pub use self::middleware::{ValidateSignature, ValidateSignatureIgnoring};
#[doc(hidden)]
pub use self::model::__Parameter;
#[doc(hidden)]
pub use self::model::find as find_model;
#[cfg(feature = "database")]
#[doc(hidden)]
pub use self::model::find_at as find_model_at;
pub use self::model::{Bound, RouteModel};
pub use self::params::Params;
#[doc(hidden)]
pub use self::params::parse as parse_params;
#[doc(hidden)]
pub use self::resource::{__AddAction, __Missing, __Probe, __SkipAction};
pub use self::resource::{Action, Actions, Resource, ResourceRoutes};
pub(crate) use self::router::Target;
pub use self::router::{Route, RouteGroup, Router};
#[doc(hidden)]
pub use self::table::Group;
pub use self::table::{CurrentRoute, RouteInfo, RouteTable};

/// Register a module of handlers as a resource, such as `resource!(photos)`.
///
/// The macro registers the routes on the variable named `route`, which is usually the routes
/// function's argument.
///
/// Each public function in the module that has an action's name gets that action's route. The
/// actions are `index`, `create`, `store`, `show`, `edit`, `update`, and `destroy`. The macro
/// ignores the module's other functions.
///
/// The macro names the resource after the module's path. It drops a leading `crate`, `self`, or
/// `super`, drops everything up to the last `handlers` module, and writes underscores as dashes.
/// For example, `blog_posts` routes `/blog-posts`, and `handlers::photos::comments` is nested in
/// `photos`, at `/photos/{photo}/comments`.
///
/// ```
/// use laravel::routing::{Router, resource};
///
/// mod photos {
///     pub async fn index() -> &'static str { "Photos" }
///     pub async fn show() -> &'static str { "A photo" }
/// }
///
/// fn routes(route: &mut Router) {
///     // GET /photos and GET /photos/{photo}...
///     resource!(photos);
/// }
/// ```
///
/// To register only some actions, list them as in a `use` declaration, such as
/// `resource!(photos::{index, show})`. A listed name that isn't an action fails to compile, and so
/// does a name listed twice. The macro returns the [`ResourceRoutes`], so you can rename the
/// resource, leave actions out, or add middleware.
///
/// This listing fails to compile because `publish` isn't an action:
///
/// ```compile_fail
/// # use laravel::routing::{Router, resource};
/// mod photos {
///     pub async fn publish() {}
/// }
///
/// fn routes(route: &mut Router) {
///     resource!(photos::{publish});
/// }
/// ```
pub use laravel_rust_http_macros::resource;

/// Check a handler's arguments, return type, and future one at a time. When a function can't
/// handle requests, the compiler then points at the part that's wrong.
///
/// The checks compile but never run, so the attribute adds no runtime cost.
///
/// ```
/// use laravel::routing::debug_handler;
/// use laravel::session::Session;
///
/// #[debug_handler]
/// async fn show(session: Session) -> String {
///     session.get::<String>("name").unwrap_or_default()
/// }
/// ```
///
/// An argument that reads the request body must come last, so this handler doesn't compile, and
/// the error points at `Valid<NewPost>`:
///
/// ```compile_fail
/// # use laravel::routing::debug_handler;
/// # use laravel::session::Session;
/// # use laravel::validation::Valid;
/// # #[derive(serde::Deserialize, laravel::validation::Validate)]
/// # #[validate(anyone)]
/// # struct NewPost { #[validate(required)] title: String }
/// #[debug_handler]
/// async fn store(Valid(post): Valid<NewPost>, session: Session) -> String {
///     post.title
/// }
/// ```
pub use laravel_rust_http_macros::debug_handler;
