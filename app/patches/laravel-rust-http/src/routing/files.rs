//! The application's route files, registered with
//! [`ApplicationBuilder::with_routing`](crate::foundation::ApplicationBuilder::with_routing).

use super::router::join;
use super::table::{Group, RouteFiles};
use super::{Route, Router};
use crate::embed::Embedded;

type RouteFile = Box<dyn FnOnce(&mut Router)>;

/// The application's route files, which
/// [`ApplicationBuilder::with_routing`](crate::foundation::ApplicationBuilder::with_routing)
/// passes to its closure.
#[derive(Default)]
pub struct Routing {
    files: Vec<(Option<Group>, RouteFile)>,
    api_prefix: Option<String>,
    #[doc(hidden)]
    pub health: Option<String>,
    #[doc(hidden)]
    pub assets: Vec<(String, Embedded)>,
}

impl Routing {
    /// Register web routes, such as pages and forms, which run within the `web` middleware group.
    pub fn web(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Web), Box::new(routes)));
        self
    }

    /// Register API routes, which are prefixed with `/api` and run within the `api` middleware
    /// group.
    pub fn api(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Api), Box::new(routes)));
        self
    }

    /// Register routes without a middleware group.
    pub fn routes(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((None, Box::new(routes)));
        self
    }

    /// Serve a package's assets, embedded with [`embed!`](crate::embed!), at
    /// `/vendor/<namespace>/<path>`. To link to them, use
    /// [`url::vendor_asset`](crate::url::vendor_asset).
    ///
    /// A file in the application's `public/vendor/<namespace>` directory takes the place of the
    /// package's file with the same path. Registering a namespace again replaces its assets.
    ///
    /// # Panics
    ///
    /// Panics when the namespace isn't a plain name such as `inspire`, for example when it
    /// contains a `/`.
    #[track_caller]
    pub fn assets(&mut self, namespace: &str, files: Embedded) -> &mut Self {
        assert!(
            crate::embed::is_plain_path(namespace) && !namespace.contains('/'),
            "`{namespace}` isn't an asset namespace: namespaces are plain names, like `inspire`"
        );
        self.assets.push((namespace.to_owned(), files));
        self
    }

    /// Answer health checks, such as a load balancer's, at `path`. The response is `200 OK` once
    /// the application has booted, and `503 Service Unavailable` if it can't boot.
    ///
    /// The health check runs before any middleware, because load balancers often probe by IP
    /// address. The application logs each check at the `debug` level, so frequent probes don't
    /// hide other requests in the log. The application fails to start if the path hides a
    /// registered route.
    pub fn health(&mut self, path: &str) -> &mut Self {
        self.health = Some(join("", path));
        self
    }

    /// Change the prefix of API routes. The default prefix is `/api`.
    pub fn api_prefix(&mut self, prefix: &str) -> &mut Self {
        self.api_prefix = Some(prefix.to_owned());
        self
    }

    #[doc(hidden)]
    pub fn collect(self) -> RouteFiles {
        let api_prefix = self.api_prefix.unwrap_or_else(|| "/api".to_owned());
        let mut files = RouteFiles::default();

        // A URI under the API prefix that matches no route gets a JSON `404`, like the errors of...
        // API routes. A fallback in an API route file replaces this one...
        if self.files.iter().any(|(group, _)| *group == Some(Group::Api)) {
            let mut router = Router::default();
            router.prefix(&api_prefix).group(|route| {
                route.fallback(super::table::not_found);
            });
            let in_api = |route| Route {
                group: Some(Group::Api),
                ..route
            };
            files.fallbacks.extend(router.fallbacks.into_iter().map(in_api));
        }

        for (group, register) in self.files {
            let mut router = Router::default();

            match group {
                Some(Group::Api) => router.prefix(&api_prefix).group(register),
                _ => register(&mut router),
            }

            let in_group = |route| Route { group, ..route };
            files.routes.extend(router.routes.into_iter().map(in_group));
            files.fallbacks.extend(router.fallbacks.into_iter().map(in_group));
        }

        files
    }
}

impl std::fmt::Debug for Routing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routing")
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}
