//! The editor's public HTTP surface, served by `serve` as its routes move over from the PHP
//! app. nginx sends each moved route here (`docker/8.4/nginx/laravel.conf`); every other
//! request still goes to PHP-FPM.

mod base_url;
pub mod channels;
pub(crate) mod exceptions;
pub mod handlers;
pub mod input;
mod middleware;
mod query;
mod response;
mod sanctum;
mod signature;
pub(crate) mod validation;

pub(crate) use base_url::{root_url, scheme_and_host};

use laravel::http::MiddlewareConfig;
use laravel::http::middleware::{ConvertEmptyStringsToNull, HandleCors, SecurityHeaders, TrimStrings};
use laravel::prelude::*;

/// The moved routes (`handlers::routes`).
pub fn routes(router: &mut Router) {
    handlers::routes(router);
}

/// The editor's global middleware. Its `bootstrap/app.php` replaces Laravel's default global
/// stack (`->use([AutoLoginMiddleware::class])`), so it has no CORS, input trimming, empty
/// strings to null, or trusted proxies, and no host check. Only the container's own nginx is
/// trusted here, so a request's address is the client's, as PHP-FPM's `REMOTE_ADDR` is. Every
/// response gets Symfony's `Cache-Control`.
pub fn middleware(middleware: &mut MiddlewareConfig) {
    middleware.remove::<SecurityHeaders>();
    middleware.remove::<HandleCors>();
    middleware.remove::<TrimStrings>();
    middleware.remove::<ConvertEmptyStringsToNull>();
    middleware.trust_hosts(["*"]);
    middleware.trust_proxies(["127.0.0.1", "::1"]);
    middleware.append(self::middleware::cache_control::SymfonyCacheControl);
}
