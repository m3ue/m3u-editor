//! The guide's pages: EPGs (`epgs`, with their form and view page), Merged EPGs, EPG Maps,
//! EPG Channels and AED Profiles.

mod aed_profiles;
mod channels;
mod epgs;
pub(super) mod maps;
mod merged;

use super::gate::any_user;
use super::uploads;
use laravel::http::middleware::LimitUploads;
use laravel::prelude::*;

use crate::http::access::OpenTo;

/// The guide's pages.
pub(super) fn routes(route: &mut Router, upload_limit: LimitUploads) {
    route
        .open_to(any_user())
        .group(|route| any_users_routes(route, upload_limit));
    // make:resource adds routes above this line
}

fn any_users_routes(route: &mut Router, upload_limit: LimitUploads) {
    aed_profiles::routes(route);
    route.get("/epgs", epgs::index);
    route.post("/epgs/process", epgs::process_selected);
    route.post("/epgs/cache", epgs::cache_selected);
    route.delete("/epgs", epgs::destroy_selected);
    route.delete("/epgs/{record}", epgs::destroy);
    route.put("/epgs/{record}/flags", epgs::flags);
    route.post("/epgs/{record}/process", epgs::process);
    route.post("/epgs/{record}/cache", epgs::cache);
    route.post("/epgs/{record}/reset", epgs::reset);
    route.post("/epgs/{record}/retry-sd-login", epgs::retry_sd_login);
    route.get("/epgs/create", epgs::form::create);
    route
        .post("/epgs", epgs::form::store)
        .middleware(upload_limit)
        .middleware(uploads::timeout());
    route.get("/epgs/{record}/edit", epgs::form::edit);
    route.get("/epgs/{record}", epgs::view::show);
    route
        .put("/epgs/{record}", epgs::form::update)
        .middleware(upload_limit)
        .middleware(uploads::timeout());
    route.post("/epgs/{record}/test-sd", epgs::form::test_sd);
    route.post("/epgs/{record}/browse-sd-lineups", epgs::form::browse_sd_lineups);
    route.get("/epgs/{record}/sd-countries", epgs::form::sd_countries);
    route.post("/epgs/{record}/sd-lineups", epgs::form::sd_lineup_search);
    route.get("/epgs/{record}/sd-account-lineups", epgs::form::sd_account_lineups);
    route.post("/epgs/{record}/manage-sd-lineups", epgs::form::manage_sd_lineups);
    route.get("/epg-channels", channels::index);
    route.post("/epg-channels/find-replace", channels::find_replace);
    route.post("/epg-channels/find-replace-reset", channels::find_replace_reset);
    route.get("/epg-channels/{record}/values", channels::values);
    route.put("/epg-channels/{record}", channels::update);
    route.put("/epg-channels/{record}/cells", channels::cells);
    route.get("/epg-maps", maps::index);
    route.post("/epg-maps", maps::store);
    route.get("/epg-maps/groups", maps::groups);
    route.post("/epg-maps/unmap", maps::unmap);
    route.post("/epg-maps/run", maps::run_selected);
    route.delete("/epg-maps", maps::destroy_selected);
    route.put("/epg-maps/{record}", maps::update);
    route.delete("/epg-maps/{record}", maps::destroy);
    route.put("/epg-maps/{record}/flags", maps::flags);
    route.post("/epg-maps/{record}/run", maps::run);
    route.post("/epg-maps/{record}/restart", maps::restart);
    route.get("/epg-maps/{record}", maps::view::show);
    route.get("/epg-maps/{record}/mapped", maps::view::mapped);
    route.get("/epg-maps/{record}/epg-channels", maps::view::epg_channels);
    route.post("/epg-maps/{record}/candidates/build", maps::view::build);
    route.post("/epg-maps/{record}/candidates/reset", maps::view::reset);
    route.post("/epg-maps/{record}/candidates/apply", maps::view::apply_selected);
    route.post("/epg-maps/{record}/candidates/skip", maps::view::skip_selected);
    route.delete("/epg-maps/{record}/candidates", maps::view::destroy_selected);
    route.post("/epg-maps/{record}/candidates/{candidate}/apply", maps::view::apply);
    route.post("/epg-maps/{record}/candidates/{candidate}/skip", maps::view::skip);
    route.post("/epg-maps/{record}/candidates/{candidate}/change", maps::view::change);
    route.post("/epg-maps/{record}/mapped/unmap", maps::view::unmap_selected);
    route.post("/epg-maps/{record}/mapped/{channel}/unmap", maps::view::unmap);
    route.get("/merged-epgs", merged::index);
    route.post("/merged-epgs", merged::store);
    route.post("/merged-epgs/process", merged::process_selected);
    route.delete("/merged-epgs", merged::destroy_selected);
    route.put("/merged-epgs/{record}", merged::update);
    route.delete("/merged-epgs/{record}", merged::destroy);
    route.put("/merged-epgs/{record}/flags", merged::flags);
    route.post("/merged-epgs/{record}/process", merged::process);
    route.post("/merged-epgs/{record}/reset", merged::reset);
    route.get("/merged-epgs/{record}", merged::view::show);
}
