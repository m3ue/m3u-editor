//! The old panel's Tools: Assets, Post Processing, Channel Scrubbers, Release Logs, System
//! Health, Debug Logs and the Job Monitor.

mod assets;
mod channel_scrubbers;
mod log_viewer;
mod post_processes;
pub(in crate::http::handlers::ui) mod queue_monitor;
mod release_logs;
mod system_health;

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
    route.get("/release-logs", release_logs::index);
    route.post("/release-logs/refresh", release_logs::refresh);
    system_health::routes(route);
    log_viewer::routes(route);
    queue_monitor::routes(route);
}
