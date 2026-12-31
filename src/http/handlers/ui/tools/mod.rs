//! The old panel's Tools: Assets, Post Processing, Channel Scrubbers, Release Logs, System
//! Health, Debug Logs and the Job Monitor.

pub(super) mod assets;
pub(super) mod channel_scrubbers;
pub(super) mod log_viewer;
pub(super) mod post_processes;
pub(in crate::http::handlers::ui) mod queue_monitor;
pub(super) mod release_logs;
pub(super) mod system_health;

use super::gate::{Section, gate};
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The tools' pages.
pub(super) fn routes(route: &mut Router) {
    route.open_to(gate(Section::Assets)).group(|route| {
        route.get("/assets", assets::index);
        route.post("/assets", assets::store);
        route.delete("/assets", assets::destroy_selected);
        route.post("/assets/rescan", assets::rescan);
        route.post("/assets/refresh-logo-repository", assets::refresh_logo_repository);
        route.delete("/assets/logo-cache", assets::clear_logo_cache);
        route.delete("/assets/{record}", assets::destroy);
        route.get("/assets/{record}/preview", assets::preview);
    });
    route
        .open_to(gate(Section::PostProcesses))
        .group(post_processes::routes);
    route
        .open_to(gate(Section::ChannelScrubbers))
        .group(channel_scrubbers::routes);
    route.open_to(gate(Section::ReleaseLogs)).group(|route| {
        route.get("/release-logs", release_logs::index);
        route.post("/release-logs/refresh", release_logs::refresh);
    });
    route.open_to(gate(Section::SystemHealth)).group(system_health::routes);
    route.open_to(gate(Section::LogViewer)).group(log_viewer::routes);
    route.open_to(gate(Section::QueueMonitor)).group(queue_monitor::routes);
}
