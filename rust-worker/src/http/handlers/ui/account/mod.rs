//! The signed-in user's own pages: signing in (`auth`, over `laravel-fortify`), their profile and
//! their API tokens.

mod api_tokens;
pub(crate) mod auth;
mod profile;

use laravel::prelude::*;

/// The account's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/profile", profile::show);
    route.post("/profile/locale", profile::update_locale);
    route.get("/personal-access-tokens", api_tokens::index);
    route.post("/personal-access-tokens", api_tokens::store);
    route.delete("/personal-access-tokens", api_tokens::destroy_selected);
    route.put("/personal-access-tokens/{record}", api_tokens::update);
    route.delete("/personal-access-tokens/{record}", api_tokens::destroy);
}
