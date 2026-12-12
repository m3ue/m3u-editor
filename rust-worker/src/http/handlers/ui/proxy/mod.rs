//! Streaming: the Stream Monitor (`monitor`).

mod monitor;

use laravel::prelude::*;

/// The domain's pages.
pub(super) fn routes(route: &mut Router) {
    monitor::routes(route);
}
