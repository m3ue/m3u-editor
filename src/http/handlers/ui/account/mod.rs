//! The signed-in user's own pages: signing in (`auth`, over `laravel-fortify`), their profile and
//! their API tokens.

pub(super) mod api_tokens;
pub(crate) mod auth;
mod external_ip;
mod notifications;
pub(crate) mod oidc;
pub(super) mod profile;
pub(super) mod table_preferences;

use super::gate::{Section, any_user, gate};
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The account's pages.
pub(super) fn routes(route: &mut Router) {
    route.open_to(any_user()).group(|route| {
        route.get("/external-ip", external_ip::show);
        route.post("/external-ip/refresh", external_ip::refresh);
        route.get("/notifications", notifications::index);
        route.post("/notifications/read", notifications::read_all);
        route.delete("/notifications", notifications::clear);
        route.post("/notifications/{record}/read", notifications::read);
        route.delete("/notifications/{record}", notifications::destroy);
        route.get("/profile", profile::show);
        route.post("/profile/locale", profile::update_locale);
        route.put("/table-preferences", table_preferences::save);
        route.post("/table-preferences/reset", table_preferences::reset);
    });
    route.open_to(gate(Section::ApiTokens)).group(|route| {
        route.get("/personal-access-tokens", api_tokens::index);
        route.post("/personal-access-tokens", api_tokens::store);
        route.delete("/personal-access-tokens", api_tokens::destroy_selected);
        route.put("/personal-access-tokens/{record}", api_tokens::update);
        route.delete("/personal-access-tokens/{record}", api_tokens::destroy);
    });
}
