//! Streaming: the Stream Monitor (`monitor`), Stream Profiles (`stream_profiles`), Watch
//! History (`watch_history`) and Watch Tracking (`watch_tracking`).

pub(super) mod monitor;
pub(super) mod stream_profiles;
pub(super) mod watch_history;
pub(super) mod watch_tracking;

use super::gate::{Section, gate};
use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    route.middleware(gate(Section::StreamMonitor)).group(monitor::routes);
    route
        .middleware(gate(Section::StreamProfiles))
        .group(stream_profiles::routes);
    route
        .middleware(gate(Section::WatchHistory))
        .group(watch_history::routes);
    route
        .middleware(gate(Section::WatchTracking))
        .group(watch_tracking::routes);
}
