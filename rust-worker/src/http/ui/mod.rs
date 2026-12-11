//! The UI: Inertia pages (React, shadcn/ui) taking over from the editor's Filament panel at the
//! same paths, resource by resource. Until a page is ported, its path shows that it isn't
//! available yet.

pub(crate) mod auth;
mod backups;
mod build;
mod cron_helper;
mod dashboard;
mod default_auth;
mod epg_form;
mod epg_channels;
mod epg_maps;
mod epg_view;
mod epgs;
mod merged_epgs;
mod lang;
mod migrate_provider;
mod not_ported;
mod playlist_tabs;
mod regex_tester;
pub mod resource;
mod source_dynamic_groups;
mod profile;
mod source_form;
mod source_output;
mod source_processing;
mod sources;
mod url_rules;
mod users;

use laravel::auth::Authenticate;
use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::inertia::{self, Props, RootPage};
use laravel::prelude::*;
use laravel::view::Html;
use laravel_rust_wayfinder::{SharedProps, typescript};
use serde::Serialize;

use crate::models::User;

/// The UI's routes, in the `web` group (session, CSRF, Inertia).
pub fn routes(route: &mut Router) {
    route.get("/handoff/{token}", auth::from_panel);
    route.get("/build/{*path}", build::show);
    route.get("/lang/{file}", lang::show);
    route.middleware(auth::hide_sign_in).group(|route| {
        route.middleware(Authenticate).group(|route| {
            route.get("/", dashboard::show);
            route.get("/profile", profile::show);
            route.get("/backups", backups::index);
            route.post("/backups", backups::store);
            route.delete("/backups", backups::destroy_selected);
            route.post("/backups/restore", backups::restore);
            route
                .post("/backups/upload", backups::upload)
                .middleware(LimitUploads::megabytes(1024))
                .middleware(Timeout::after(60.minutes()));
            route.get("/backups/{disk}/{path}/download", backups::download);
            route.delete("/backups/{disk}/{path}", backups::destroy);
            route.get("/users", users::index);
            route.post("/users", users::store);
            route.delete("/users", users::destroy_selected);
            route.post("/users/notify", users::notify_selected);
            route.post("/users/notify-all", users::notify_all);
            route.put("/users/{record}", users::update);
            route.delete("/users/{record}", users::destroy);
            route.post("/users/{record}/notify", users::notify);
            route.post("/users/{record}/impersonate", users::impersonate);
            route.post("/impersonate/leave", users::leave);
            route.get("/cron-helper", cron_helper::show);
            route.get("/regex-tester", regex_tester::test);
            route.get("/regex-tester/samples", regex_tester::samples);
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
            route.get("/epgs/create", epg_form::create);
            route.post("/epgs", epg_form::store);
            route.get("/epgs/{record}/edit", epg_form::edit);
            route.get("/epgs/{record}", epg_view::show);
            route.put("/epgs/{record}", epg_form::update);
            route.post("/epgs/{record}/test-sd", epg_form::test_sd);
            route.post("/epgs/{record}/browse-sd-lineups", epg_form::browse_sd_lineups);
            route.get("/epgs/{record}/sd-countries", epg_form::sd_countries);
            route.post("/epgs/{record}/sd-lineups", epg_form::sd_lineup_search);
            route.get("/epgs/{record}/sd-account-lineups", epg_form::sd_account_lineups);
            route.post("/epgs/{record}/manage-sd-lineups", epg_form::manage_sd_lineups);
            route.get("/epg-channels", epg_channels::index);
            route.post("/epg-channels/find-replace", epg_channels::find_replace);
            route.post("/epg-channels/find-replace-reset", epg_channels::find_replace_reset);
            route.get("/epg-channels/{record}/values", epg_channels::values);
            route.put("/epg-channels/{record}", epg_channels::update);
            route.put("/epg-channels/{record}/cells", epg_channels::cells);
            route.get("/epg-maps", epg_maps::index);
            route.post("/epg-maps", epg_maps::store);
            route.get("/epg-maps/groups", epg_maps::groups);
            route.post("/epg-maps/unmap", epg_maps::unmap);
            route.post("/epg-maps/run", epg_maps::run_selected);
            route.delete("/epg-maps", epg_maps::destroy_selected);
            route.put("/epg-maps/{record}", epg_maps::update);
            route.delete("/epg-maps/{record}", epg_maps::destroy);
            route.put("/epg-maps/{record}/flags", epg_maps::flags);
            route.post("/epg-maps/{record}/run", epg_maps::run);
            route.post("/epg-maps/{record}/restart", epg_maps::restart);
            route.get("/merged-epgs", merged_epgs::index);
            route.post("/merged-epgs", merged_epgs::store);
            route.post("/merged-epgs/process", merged_epgs::process_selected);
            route.delete("/merged-epgs", merged_epgs::destroy_selected);
            route.put("/merged-epgs/{record}", merged_epgs::update);
            route.delete("/merged-epgs/{record}", merged_epgs::destroy);
            route.put("/merged-epgs/{record}/flags", merged_epgs::flags);
            route.post("/merged-epgs/{record}/process", merged_epgs::process);
            route.post("/merged-epgs/{record}/reset", merged_epgs::reset);
            route.get("/playlists", sources::index);
            route.post("/playlists/process", sources::process_selected);
            route.post("/playlists/reset", sources::reset_selected);
            route.delete("/playlists", sources::destroy_selected);
            route.delete("/playlists/{record}", sources::destroy);
            route.put("/playlists/{record}/flags", sources::flags);
            route.post("/playlists/{record}/process", sources::process);
            route.post("/playlists/{record}/reset", sources::reset);
            route.post("/playlists/{record}/reset-processing", sources::reset_processing);
            route.post("/playlists/{record}/process-series", sources::process_series);
            route.post("/playlists/{record}/process-vod", sources::process_vod);
            route.post("/playlists/{record}/fetch-tmdb-series", sources::fetch_tmdb_series);
            route.post("/playlists/{record}/fetch-tmdb-vod", sources::fetch_tmdb_vod);
            route.post("/playlists/{record}/merge-with-local-media", sources::merge_with_local_media);
            route.post("/playlists/{record}/duplicate", sources::duplicate);
            route.post("/playlists/{record}/copy-changes", sources::copy_changes);
            route.get("/playlists/{record}/migrate-provider", migrate_provider::show);
            route.post("/playlists/{record}/migrate-provider/preview", migrate_provider::preview);
            route.post("/playlists/{record}/migrate-provider/apply", migrate_provider::apply);
            route.post("/playlists/{record}/migrate-provider/include", migrate_provider::include);
            route.post("/playlists/{record}/migrate-provider/exclude", migrate_provider::exclude);
            route.get("/playlists/{record}/migrate-provider/target-channels", migrate_provider::target_channel_search);
            route.put("/playlists/{record}/migrate-provider/rows/{row}", migrate_provider::update_row);
            route.post("/playlists/{record}/migrate-provider/rows/{row}/match", migrate_provider::change_match);
            route.post("/playlists/{record}/purge-series", sources::purge_series);
            route.get("/playlists/{record}/links/{kind}", sources::link);
            route.get("/playlists/create", source_form::create);
            route.post("/playlists", source_form::store);
            route.get("/playlists/{record}/edit", source_form::edit);
            route.put("/playlists/{record}", source_form::update);
            route.post("/playlists/{record}/test-xtream", source_form::test_xtream);
            route.post("/playlists/{record}/test-fallback-url", source_form::test_fallback_url);
            route.post("/playlists/{record}/test-primary-profile", source_form::test_primary_profile);
            route.post("/playlists/{record}/test-profile", source_form::test_profile);
            route.get("/playlists/{record}/auto-add-channels", source_processing::auto_add_channels);
            route.post("/playlists/{record}/source-groups/{kind}", source_processing::source_groups);
            route.post("/playlists/{record}/source-categories", source_processing::source_categories);
            route.post("/playlists/{record}/provider-timezone", source_output::provider_timezone);
            route.get("/playlists/{record}/dynamic-groups/genres", source_dynamic_groups::genres);
            route.get("/playlists/{record}/dynamic-groups/preview", source_dynamic_groups::preview);
            route.get("/playlists/{record}/dynamic-groups/providers", source_dynamic_groups::providers);
            // make:resource adds routes above this line
        });
    });
    not_ported::routes(route);
}

/// The signed-in user, as every page sees them.
#[typescript]
#[derive(Serialize)]
pub struct AuthUser {
    id: i64,
    name: String,
    email: String,
    avatar_url: Option<String>,
    is_admin: bool,
}

impl From<&User> for AuthUser {
    fn from(user: &User) -> Self {
        Self {
            id: user.id,
            name: user.name.clone(),
            email: user.email.clone(),
            avatar_url: user.avatar_url.clone(),
            is_admin: user.is_admin,
        }
    }
}

/// The props every page gets.
#[derive(SharedProps)]
pub struct Shared {
    /// The product's name.
    name: String,
    /// The signed-in user, `null` for guests.
    user: Option<AuthUser>,
    /// The user's language (`SeedLocaleFromUser`): theirs, else the app's.
    locale: String,
    /// An admin is signed in as `user` (Users' "Impersonate"), and may leave.
    impersonating: bool,
    /// `AUTO_LOGIN`: everyone is signed in as one user, so there are no accounts to manage.
    auto_login: bool,
    /// The user must choose a new password before going on (`ForcePasswordChange`).
    must_change_password: bool,
}

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        let user: Option<User> = request.user().await?;
        let locale = user
            .as_ref()
            .and_then(|user| user.locale.clone())
            .filter(|locale| !locale.is_empty())
            .unwrap_or_else(crate::support::lang::locale);
        Ok(Shared {
            name: "M3U Editor".to_owned(),
            user: user.as_ref().map(AuthUser::from),
            locale,
            impersonating: laravel_impersonate::ImpersonateManager::is_impersonating(request.session()?),
            auto_login: crate::config::auto_login(),
            must_change_password: user
                .as_ref()
                .is_some_and(|user| user.must_change_password && auth::manages_password(user)),
        }
        .into_props())
    }

    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        // The worker runs without its source tree, so the root view is embedded
        page.view("editor::app").render()
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
