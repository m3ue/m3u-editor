//! The editor's public HTTP surface, served by `serve` as its routes move over from the PHP
//! app. nginx sends each moved route here (`docker/8.4/nginx/laravel.conf`); every other
//! request still goes to PHP-FPM.

mod aiostreams_proxy;
pub mod api_docs;
mod base_url;
mod cache_control;
mod client_api;
mod dispatcharr;
mod dvr_api;
mod dvr_callback;
mod dvr_stream;
mod epg;
mod epg_api;
pub(crate) mod files;
mod hdhr;
mod images;
pub mod input;
mod media_proxy;
mod network;
mod network_hls;
pub(crate) mod panel;
mod playlist;
mod proxy_callback;
mod query;
mod response;
mod sanctum;
mod sanctum_api;
mod signature;
mod stream;
mod throttle;
mod tv_api;
pub mod ui;
mod xtream;

pub(crate) use base_url::{root_url, scheme_and_host};

use laravel::http::MiddlewareConfig;
use laravel::http::middleware::{ConvertEmptyStringsToNull, HandleCors, SecurityHeaders, TrimStrings};
use laravel::prelude::*;

/// The moved routes. They run without the `web` group: the editor's session and CSRF cookies
/// mean nothing to the players and devices that call them.
pub fn routes(router: &mut Router) {
    aiostreams_proxy::routes(router);
    client_api::routes(router);
    dispatcharr::routes(router);
    dvr_api::routes(router);
    dvr_callback::routes(router);
    dvr_stream::routes(router);
    epg::routes(router);
    epg_api::routes(router);
    files::routes(router);
    hdhr::routes(router);
    images::routes(router);
    media_proxy::routes(router);
    network::routes(router);
    network_hls::routes(router);
    panel::routes(router);
    playlist::routes(router);
    proxy_callback::routes(router);
    sanctum_api::routes(router);
    xtream::routes(router);
    stream::routes(router);
    tv_api::routes(router);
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
    middleware.append(cache_control::SymfonyCacheControl);
}
