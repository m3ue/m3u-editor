use std::collections::HashMap;
use std::fmt;
use std::panic::Location;

use super::handler::Handler;
use http::Method;

use super::router::{Route, Router, join};
use crate::head::Head;
use crate::http::{IntoMiddleware, MiddlewareGroup};
use crate::str::Str;

/// One of a resource's conventional actions. The table lists each action's method and URI, both
/// for a resource such as `photos` and for a [single](ResourceRoutes::single) resource such as
/// `profile`.
///
/// | Action | Method | URI | Single URI |
/// | --- | --- | --- | --- |
/// | `Index` | `GET` | `/photos` | |
/// | `Create` | `GET` | `/photos/create` | `/profile/create` |
/// | `Store` | `POST` | `/photos` | `/profile` |
/// | `Show` | `GET` | `/photos/{photo}` | `/profile` |
/// | `Edit` | `GET` | `/photos/{photo}/edit` | `/profile/edit` |
/// | `Update` | `PUT`, `PATCH` | `/photos/{photo}` | `/profile` |
/// | `Destroy` | `DELETE` | `/photos/{photo}` | `/profile` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// List the resources.
    Index,
    /// Show the form for creating a resource.
    Create,
    /// Store a new resource.
    Store,
    /// Show a resource.
    Show,
    /// Show the form for editing a resource.
    Edit,
    /// Update a resource.
    Update,
    /// Delete a resource.
    Destroy,
}

impl Action {
    fn methods(self) -> &'static [Method] {
        match self {
            Self::Index | Self::Create | Self::Show | Self::Edit => &[Method::GET],
            Self::Store => &[Method::POST],
            Self::Update => &[Method::PUT, Method::PATCH],
            Self::Destroy => &[Method::DELETE],
        }
    }

    const fn is_member(self) -> bool {
        matches!(self, Self::Show | Self::Edit | Self::Update | Self::Destroy)
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Create => "/create",
            Self::Edit => "/edit",
            _ => "",
        }
    }
}

/// One action or several actions, for the [`ResourceRoutes`] methods that take actions, such as
/// `Action::Show` or `[Action::Show, Action::Update]`.
pub trait Actions {
    /// The actions, in the order given.
    fn into_actions(self) -> Vec<Action>;
}

impl Actions for Action {
    fn into_actions(self) -> Vec<Action> {
        vec![self]
    }
}

impl<const N: usize> Actions for [Action; N] {
    fn into_actions(self) -> Vec<Action> {
        self.to_vec()
    }
}

impl Actions for &[Action] {
    fn into_actions(self) -> Vec<Action> {
        self.to_vec()
    }
}

type Register = Box<dyn FnOnce(&Router) -> Route>;

/// A resource's handlers, one for each action it handles, for [`Router::resource`].
///
/// The [`resource!`](crate::routing::resource) macro builds a `Resource` from a module's handlers
/// that are named after their actions. For handlers with other names, build one yourself. If you
/// set an action twice, the later handler wins:
///
/// ```
/// # use laravel::routing::{Resource, Router};
/// # async fn list_photos() {}
/// fn routes(route: &mut Router) {
///     route.resource("photos", Resource::new().index(list_photos));
/// }
/// ```
#[derive(Default)]
#[must_use = "a resource does nothing until it's registered with `route.resource(..)`"]
pub struct Resource {
    handlers: Vec<(Action, Register)>,
}

macro_rules! actions {
    ($($name:ident => $action:ident: $description:literal),* $(,)?) => {
        $(
            #[doc = $description]
            #[track_caller]
            pub fn $name<H, T>(self, handler: H) -> Self
            where
                H: Handler<T>,
                T: 'static,
            {
                self.action(Action::$action, handler)
            }
        )*
    };
}

impl Resource {
    /// A resource with no actions yet.
    pub fn new() -> Self {
        Self::default()
    }

    #[track_caller]
    fn action<H, T>(mut self, action: Action, handler: H) -> Self
    where
        H: Handler<T>,
        T: 'static,
    {
        self.handlers.retain(|(existing, _)| *existing != action);
        let location = Location::caller();
        self.handlers.push((
            action,
            Box::new(move |router: &Router| Route {
                location,
                ..router.handler_route(action.methods(), "", handler)
            }),
        ));
        self
    }

    actions! {
        index => Index: "Handle listing the resources: `GET /photos`.",
        create => Create: "Handle showing the form for a new resource: `GET /photos/create`.",
        store => Store: "Handle storing a new resource: `POST /photos`.",
        show => Show: "Handle showing a resource: `GET /photos/{photo}`.",
        edit => Edit: "Handle showing the form for editing a resource: `GET /photos/{photo}/edit`.",
        update => Update: "Handle updating a resource: `PUT` and `PATCH /photos/{photo}`.",
        destroy => Destroy: "Handle deleting a resource: `DELETE /photos/{photo}`.",
    }
}

impl fmt::Debug for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.handlers.iter().map(|(action, _)| action))
            .finish()
    }
}

#[doc(hidden)]
#[derive(Debug)]
pub struct __Missing;

#[doc(hidden)]
#[derive(Debug)]
pub struct __Probe<T>(pub T);

#[doc(hidden)]
pub trait __SkipAction {
    fn __action(&self, resource: Resource, action: Action) -> Resource;
}

impl __SkipAction for __Probe<__Missing> {
    fn __action(&self, resource: Resource, _: Action) -> Resource {
        resource
    }
}

#[doc(hidden)]
pub trait __AddAction<T> {
    #[track_caller]
    fn __action(&self, resource: Resource, action: Action) -> Resource;
}

impl<H, T> __AddAction<T> for &__Probe<H>
where
    H: Handler<T>,
    T: 'static,
{
    #[track_caller]
    fn __action(&self, resource: Resource, action: Action) -> Resource {
        resource.action(action, self.0.clone())
    }
}

/// A resource's routes. [`Router::resource`] and [`resource!`](crate::routing::resource) return
/// them so you can configure them further.
///
/// Laravel registers the routes when this value drops, at the end of the statement that registers
/// the resource:
///
/// ```
/// use laravel::http::middleware::PreventRequestForgery;
/// use laravel::routing::{Action, Router, resource};
/// # use laravel::http::{Next, Request, Response, middleware};
/// # #[middleware]
/// # async fn authenticate(request: Request, next: Next) -> Response { next.run(request).await }
/// # mod photos { pub mod comments {
/// #     pub async fn index() {}
/// #     pub async fn store() {}
/// #     pub async fn show() {}
/// #     pub async fn destroy() {}
/// # } }
///
/// fn routes(route: &mut Router) {
///     resource!(photos::comments)
///         .shallow()
///         .middleware_for([Action::Store, Action::Destroy], authenticate)
///         .without_middleware_for::<PreventRequestForgery>(Action::Store);
/// }
/// ```
pub struct ResourceRoutes<'a> {
    router: &'a mut Router,
    name: String,
    shape: Shape,
    parameters: HashMap<String, String>,
    routes: Vec<(Action, Route)>,
}

/// How a resource's URIs name its instance and its parents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `/photos/{photo}/comments/{comment}`.
    Nested,
    /// `/comments/{comment}` for the actions on one existing comment.
    Shallow,
    /// `/profile`, without an instance.
    Single,
}

impl<'a> ResourceRoutes<'a> {
    pub(super) fn register(router: &'a mut Router, name: &str, resource: Resource) -> Self {
        let routes = resource
            .handlers
            .into_iter()
            .map(|(action, register)| (action, register(router)))
            .collect();

        Self {
            router,
            name: name.trim_matches('/').to_owned(),
            shape: Shape::Nested,
            parameters: HashMap::new(),
            routes,
        }
    }

    /// Add middleware to every action's route.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let middleware = middleware.into_group();
        for (_, route) in &mut self.routes {
            route.middleware(middleware.clone());
        }
        self
    }

    /// Merge head metadata into every action's route, as [`Route::with_head`] does.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "each action's route takes a copy, and routes take values like `Route::with_head`"
    )]
    pub fn with_head(&mut self, head: Head) -> &mut Self {
        for (_, route) in &mut self.routes {
            route.with_head(head.clone());
        }
        self
    }

    /// Add middleware to the routes of some actions, such as
    /// `.middleware_for(Action::Show, authenticate)` or
    /// `.middleware_for([Action::Store, Action::Update], authenticate)`.
    pub fn middleware_for(&mut self, actions: impl Actions, middleware: impl IntoMiddleware) -> &mut Self {
        let middleware: MiddlewareGroup = middleware.into_group();
        for route in self.routes_for(actions) {
            route.middleware(middleware.clone());
        }
        self
    }

    /// Opt every action's route out of middleware of type `M`, even when the middleware comes from
    /// a group.
    pub fn without_middleware<M: 'static>(&mut self) -> &mut Self {
        for (_, route) in &mut self.routes {
            route.without_middleware::<M>();
        }
        self
    }

    /// Opt the routes of some actions out of middleware of type `M`, even when the middleware comes
    /// from a group, such as `.without_middleware_for::<PreventRequestForgery>(Action::Store)`.
    pub fn without_middleware_for<M: 'static>(&mut self, actions: impl Actions) -> &mut Self {
        for route in self.routes_for(actions) {
            route.without_middleware::<M>();
        }
        self
    }

    /// Scope every nested model binding of every action's route to its parent, as
    /// [`Route::scope_bindings`] does.
    pub fn scope_bindings(&mut self) -> &mut Self {
        for (_, route) in &mut self.routes {
            route.scope_bindings();
        }
        self
    }

    /// Bind each model of every action's route by its own parameter alone, even a parameter with a
    /// custom key, as [`Route::without_scoped_bindings`] does.
    pub fn without_scoped_bindings(&mut self) -> &mut Self {
        for (_, route) in &mut self.routes {
            route.without_scoped_bindings();
        }
        self
    }

    /// Name the resource instead of naming it after its module's path. For example,
    /// `.name("photos.comments")` names the comments on a photo, with URIs such as
    /// `/photos/{photo}/comments`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.trim_matches('/').to_owned();
        self
    }

    /// Leave out some of the module's actions, such as `.except(Action::Destroy)` or
    /// `.except([Action::Create, Action::Edit])`.
    pub fn except(&mut self, actions: impl Actions) -> &mut Self {
        let actions = actions.into_actions();
        self.routes.retain(|(action, _)| !actions.contains(action));
        self
    }

    /// Make this a single resource, such as the user's `profile`, whose URIs don't name an
    /// instance, such as `/profile` and `/profile/edit`. A single resource can't have an `index`
    /// action.
    ///
    /// ```
    /// use laravel::routing::{Router, resource};
    /// # mod profile {
    /// #     pub async fn show() {}
    /// #     pub async fn edit() {}
    /// #     pub async fn update() {}
    /// # }
    ///
    /// fn routes(route: &mut Router) {
    ///     // GET /profile, GET /profile/edit, and PUT and PATCH /profile...
    ///     resource!(profile).single();
    /// }
    /// ```
    pub fn single(&mut self) -> &mut Self {
        self.shape = Shape::Single;
        self
    }

    /// For a nested resource, such as `photos.comments`, register the actions on one existing item
    /// without the parent in the URI. The routes use `/comments/{comment}` rather than
    /// `/photos/{photo}/comments/{comment}`. The `index`, `create`, and `store` actions keep the
    /// parent.
    pub fn shallow(&mut self) -> &mut Self {
        if self.shape == Shape::Nested {
            self.shape = Shape::Shallow;
        }
        self
    }

    /// Name the parameters of some of the resource's segments, instead of using each segment's
    /// singular. For example, `.parameters([("users", "admin_user")])` routes
    /// `/users/{admin_user}`. Write a segment as its module name or as its URI, such as
    /// `blog_posts` or `blog-posts`. The application fails to start if a segment isn't one of the
    /// resource's segments.
    pub fn parameters<'n>(&mut self, names: impl IntoIterator<Item = (&'n str, &'n str)>) -> &mut Self {
        self.parameters.extend(
            names
                .into_iter()
                .map(|(segment, name)| (segment.replace('_', "-"), name.to_owned())),
        );
        self
    }

    fn routes_for(&mut self, actions: impl Actions) -> impl Iterator<Item = &mut Route> {
        let actions = actions.into_actions();
        self.routes
            .iter_mut()
            .filter(move |(action, _)| actions.contains(action))
            .map(|(_, route)| route)
    }

    /// Why the action's route can't be registered, if it can't.
    fn problem(&self, action: Action) -> Option<String> {
        let name = &self.name;
        let segments = || name.split('.');

        if name.is_empty()
            || segments().any(|segment| segment.is_empty() || segment.contains(['/', '{', '}', '?', '*']))
        {
            return Some(format!(
                "`{name}` isn't a resource name: name it like `photos`, or `photos.comments` for a nested resource"
            ));
        }
        if self.shape == Shape::Single && action == Action::Index {
            return Some(format!(
                "the single resource `{name}` can't have an `index` action, since there's only one: leave it out with `.except(Action::Index)`"
            ));
        }
        let unknown = self
            .parameters
            .keys()
            .filter(|key| !segments().any(|segment| segment.replace('_', "-") == **key))
            .min()?;

        Some(format!(
            "`{unknown}` isn't a segment of the resource `{name}`, so `.parameters(..)` can't name its parameter"
        ))
    }

    fn uri(&self, action: Action) -> String {
        let segments: Vec<&str> = self.name.split('.').collect();
        let Some((last, parents)) = segments.split_last() else {
            return String::new();
        };

        let own = if action.is_member() && self.shape != Shape::Single {
            format!("/{last}/{{{}}}", self.parameter(last))
        } else {
            format!("/{last}")
        };
        let shallow = self.shape == Shape::Shallow && action.is_member();
        let mut uri: Vec<String> = Vec::new();
        if !shallow {
            uri.extend(
                parents
                    .iter()
                    .map(|segment| format!("/{segment}/{{{}}}", self.parameter(segment))),
            );
        }

        uri.push(own);
        uri.push(action.suffix().to_owned());

        uri.concat()
    }

    fn parameter(&self, segment: &str) -> String {
        self.parameters
            .get(&segment.replace('_', "-"))
            .cloned()
            .unwrap_or_else(|| segment.singular().replace('-', "_"))
    }
}

impl Drop for ResourceRoutes<'_> {
    fn drop(&mut self) {
        for (action, mut route) in std::mem::take(&mut self.routes) {
            route.uri = join(self.router.prefix_of_group(), &self.uri(action));
            route.problem = self.problem(action);
            self.router.push(route);
        }
    }
}

impl fmt::Debug for ResourceRoutes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceRoutes")
            .field("name", &self.name)
            .field("shape", &self.shape)
            .field(
                "actions",
                &self.routes.iter().map(|(action, _)| action).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}
