//! Streaming: the Stream Monitor (`monitor`), Stream Profiles (`stream_profiles`), Watch
//! History (`watch_history`) and Watch Tracking (`watch_tracking`).

mod monitor;
mod stream_profiles;
mod watch_history;
mod watch_tracking;

use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    monitor::routes(route);
    stream_profiles::routes(route);
    watch_history::routes(route);
    watch_tracking::routes(route);
}
