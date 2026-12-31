//! Streaming: the Stream Monitor (`monitor`), Stream Profiles (`stream_profiles`), Watch
//! History (`watch_history`) and Watch Tracking (`watch_tracking`).

pub(super) mod monitor;
pub(super) mod stream_profiles;
pub(super) mod watch_history;
pub(super) mod watch_tracking;

use super::gate::{Section, gate};
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    route.open_to(gate(Section::StreamMonitor)).group(monitor::routes);
    route
        .open_to(gate(Section::StreamProfiles))
        .group(stream_profiles::routes);
    route.open_to(gate(Section::WatchHistory)).group(watch_history::routes);
    route
        .open_to(gate(Section::WatchTracking))
        .group(watch_tracking::routes);
}
