//! The old panel's Tools: Assets, Post Processing and Channel Scrubbers.

mod assets;
mod channel_scrubbers;
mod post_processes;

use laravel::prelude::*;

/// The tools' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/assets", assets::index);
    route.post("/assets", assets::store);
    route.delete("/assets", assets::destroy_selected);
    route.post("/assets/rescan", assets::rescan);
    route.post("/assets/refresh-logo-repository", assets::refresh_logo_repository);
    route.delete("/assets/logo-cache", assets::clear_logo_cache);
    route.delete("/assets/{record}", assets::destroy);
    route.get("/assets/{record}/preview", assets::preview);
    post_processes::routes(route);
    channel_scrubbers::routes(route);
}
