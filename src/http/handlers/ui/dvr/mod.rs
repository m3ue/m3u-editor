//! The DVR's pages: Browse Shows (`browse`), Recordings (`recordings`, with the recording's page) and Recording Rules
//! (`rules`, with their form).

pub(super) mod browse;
pub(crate) mod recordings;
pub(super) mod rules;

use laravel::prelude::*;

/// The DVR's pages.
pub(super) fn routes(route: &mut Router) {
    browse::routes(route);
    recordings::routes(route);
    rules::routes(route);
}
