//! Streaming: the Stream Monitor (`monitor`), Stream Profiles (`stream_profiles`), Watch
//! History (`watch_history`) and Watch Tracking (`watch_tracking`).

pub(super) mod monitor;
pub(super) mod stream_profiles;
pub(super) mod watch_history;
pub(super) mod watch_tracking;

use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    monitor::routes(route);
    stream_profiles::routes(route);
    watch_history::routes(route);
    watch_tracking::routes(route);
}
