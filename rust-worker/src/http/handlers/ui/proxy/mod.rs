//! Streaming: the Stream Monitor (`monitor`) and Stream Profiles (`stream_profiles`).

mod monitor;
mod stream_profiles;

use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    monitor::routes(route);
    stream_profiles::routes(route);
}
