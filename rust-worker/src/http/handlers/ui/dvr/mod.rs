//! The DVR's pages: Recordings (`recordings`, with the recording's page) and Recording Rules
//! (`rules`, with their form).

mod recordings;
mod rules;

use laravel::prelude::*;

/// The DVR's pages.
pub(super) fn routes(route: &mut Router) {
    recordings::routes(route);
    rules::routes(route);
}
