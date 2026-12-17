//! The security headers that every response carries.

use http::{HeaderValue, header};

use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

/// Adds two security headers to every response:
///
/// - `X-Frame-Options: SAMEORIGIN`, so only your own pages may show your pages in a frame. This
///   stops other sites from hiding your pages inside theirs to trick users into clicking.
/// - `X-Content-Type-Options: nosniff`, so browsers use the `Content-Type` you send instead of
///   guessing one from the content. This stops an uploaded file from running as a script.
///
/// `SecurityHeaders` is global middleware, so error pages and files from `public/` carry the
/// headers too. A header that the response already has wins.
///
/// Global middleware run before routing, so a route can't skip them. To let other sites frame a
/// page, such as an embeddable widget, move `SecurityHeaders` into the `web` group, then exclude
/// it from the widget's route:
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::SecurityHeaders;
/// use laravel::routing::Router;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.remove::<SecurityHeaders>().web(|web| {
///         web.prepend(SecurityHeaders);
///     });
/// }
///
/// # async fn widget() {}
/// fn routes(route: &mut Router) {
///     route.get("/widget", widget).without_middleware::<SecurityHeaders>();
/// }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct SecurityHeaders;

impl SecurityHeaders {
    pub(crate) fn apply(headers: &mut http::HeaderMap) {
        headers
            .entry(header::X_FRAME_OPTIONS)
            .or_insert(HeaderValue::from_static("SAMEORIGIN"));
        headers
            .entry(header::X_CONTENT_TYPE_OPTIONS)
            .or_insert(HeaderValue::from_static("nosniff"));
    }
}

impl Middleware for SecurityHeaders {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let mut response = next.run(request).await;
        Self::apply(response.headers_mut());

        Ok(response)
    }
}
