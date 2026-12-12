//! The signed-in user's own pages: signing in (`auth`, over `laravel-fortify`) and their profile.

pub(crate) mod auth;
mod profile;

use laravel::prelude::*;

/// The account's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/profile", profile::show);
    route.post("/profile/locale", profile::update_locale);
}
