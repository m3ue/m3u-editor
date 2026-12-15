use http::Method;

use crate::routing::{Route, Router, Target};

impl Router {
    /// Renders a [view](super::view()) for `GET` and `HEAD` requests, for a page that needs no
    /// handler of its own. The view receives only the data shared with every view.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.view("/about", "about");
    /// }
    /// ```
    ///
    /// Like a redirect route, the route has no handler, so [`url::route`](crate::url::route)
    /// can't link to it.
    #[track_caller]
    pub fn view(&mut self, uri: &str, name: &str) -> &mut Route {
        let view = super::view(name, ());
        let handler = move || {
            let view = view.clone();
            async move { view }
        };

        let route = self.route(&[Method::GET], uri, handler, Target::View(name.to_owned()));
        self.push(route)
    }
}
