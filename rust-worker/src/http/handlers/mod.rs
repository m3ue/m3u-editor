//! The route handlers: the public routes moved over from the PHP app (the outputs, the Xtream and
//! token APIs, the proxy's callbacks), the panel API, and the UI (`ui`).

mod aiostreams_proxy;
pub mod api_docs;
mod client_api;
mod dispatcharr;
mod dvr_api;
mod dvr_callback;
mod dvr_stream;
mod epg;
pub(crate) mod epg_api;
pub(crate) mod files;
mod hdhr;
pub(crate) mod images;
mod media_proxy;
mod network;
mod network_hls;
mod network_playlist;
pub(crate) mod panel;
mod playlist;
mod proxy_callback;
mod sanctum_api;
mod shortcuts;
mod stream;
mod tv_api;
pub mod ui;
pub(crate) mod xtream;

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
    network_playlist::routes(router);
    shortcuts::routes(router);
    panel::routes(router);
    playlist::routes(router);
    proxy_callback::routes(router);
    sanctum_api::routes(router);
    xtream::routes(router);
    stream::routes(router);
    tv_api::routes(router);
}
