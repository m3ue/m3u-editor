//! The UI: Inertia pages (React, shadcn/ui) taking over from the editor's Filament panel at the
//! same paths, resource by resource. Until a page is ported, its path shows that it isn't
//! available yet.

pub(crate) mod account;
pub(crate) mod admin;
mod build;
mod content;
pub(crate) mod copilot;
pub(crate) mod dashboard;
mod devices;
pub(crate) mod dvr;
mod epg;
mod gate;
mod lang;
mod live_status;
pub(crate) mod media;
mod nav_access;
mod nav_badges;
pub(crate) mod networks;
mod not_ported;
mod player;
pub(crate) mod playlists;
mod plugins;
mod proxy;
pub mod resource;
mod settings;
mod tools;
pub mod uploads;

use laravel::auth::Authenticate;
use laravel::http::middleware::LimitUploads;
use laravel::inertia::{self, Props, RootPage};
use laravel::prelude::*;
use laravel::view::Html;
use laravel_rust_wayfinder::{SharedProps, typescript};
use serde::Serialize;

use crate::http::access::{self, OpenTo};
use crate::models::User;

/// The UI's routes, in the `web` group (session, CSRF, Inertia). Each domain module registers its
/// own pages' routes. `upload_limit` is for those that take large files ([`uploads::limit`]).
pub fn routes(route: &mut Router, upload_limit: LimitUploads) {
    access::closed(route).group(|route| {
        route.open_to(access::public()).group(|route| {
            route.get("/auth/oidc/redirect", account::oidc::redirect);
            route.get("/auth/oidc/callback", account::oidc::callback);
            route.get("/build/{*path}", build::show);
            route.get("/lang/{file}", lang::show);
            not_ported::routes(route);
        });
        // The EPG viewer's playlist guide, for the session that may make it playable
        route
            .get(
                "/api/epg/playlist/{uuid}/data",
                crate::http::handlers::epg_api::playlist_data,
            )
            .open_to(access::address());
        // Signed in, the pages translate in the user's language
        route
            .middleware(account::profile::translate_in_user_locale)
            .middleware(account::auth::hide_sign_in)
            .middleware(Authenticate)
            .group(|route| signed_in_routes(route, upload_limit));
    });
}

/// The pages, each open to who its domain says: a section, admins or any user (`gate`).
fn signed_in_routes(route: &mut Router, upload_limit: LimitUploads) {
    route.open_to(gate::any_user()).group(|route| {
        route.get("/", dashboard::show);
        route.get("/dashboard/proxy", dashboard::proxy);
        route.get("/live-status", live_status::show);
        resource::routes(route);
        player::routes(route);
    });
    account::routes(route);
    admin::routes(route, upload_limit);
    content::routes(route);
    tools::routes(route);
    epg::routes(route, upload_limit);
    route.open_to(gate::gate(gate::Section::Dvr)).group(dvr::routes);
    playlists::routes(route, upload_limit);
    media::routes(route);
    proxy::routes(route);
    route.open_to(gate::admins()).group(settings::routes);
    route
        .open_to(gate::gate(gate::Section::Networks))
        .group(networks::routes);
    devices::routes(route);
    route.open_to(gate::gate(gate::Section::Plugins)).group(plugins::routes);
    route.open_to(gate::gate(gate::Section::Copilot)).group(copilot::routes);
    // make:resource adds domains above this line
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

/// The images an image shows in place of a missing or broken one (Settings > Assets'
/// placeholders, else the bundled defaults; `LogoCacheService::getPlaceholderUrl()`).
#[typescript]
#[derive(Serialize)]
pub struct Placeholders {
    logo: String,
    poster: String,
    episode: String,
}

impl Placeholders {
    fn from_settings(settings: Option<&crate::support::settings::GeneralSettings>) -> Self {
        // Relative to this server, so the defaults load from wherever the page is opened
        let environment =
            crate::playlist::output::m3u::Environment::new(String::new(), settings.cloned().unwrap_or_default());
        Self {
            logo: environment.placeholder("logo"),
            poster: environment.placeholder("poster"),
            episode: environment.placeholder("episode"),
        }
    }
}

/// The props every page gets.
#[derive(SharedProps)]
pub struct Shared {
    /// The product's name.
    name: String,
    /// The editor's version and its GitHub repository, for the footer.
    version: String,
    repository: String,
    /// Where to support the project (`dev.kofi`).
    support_url: Option<String>,
    /// The signed-in user, `null` for guests.
    user: Option<AuthUser>,
    /// The user's language (`SeedLocaleFromUser`): theirs, else the app's.
    locale: String,
    /// An admin is signed in as `user` (Users' "Impersonate"), and may leave.
    impersonating: bool,
    /// `AUTO_LOGIN`: everyone is signed in as one user, so there are no accounts to manage.
    auto_login: bool,
    /// The user's table columns (shown and in order), by table key (`account::table_preferences`).
    table_preferences: std::collections::BTreeMap<String, serde_json::Value>,
    /// The user must choose a new password before going on (`ForcePasswordChange`).
    must_change_password: bool,
    /// The header shows the queue indicator: to admins, while General's "Show queue indicator" is on.
    queue_indicator: bool,
    /// The header shows the server's WAN address (General's "Output WAN address in menu"), which it
    /// fetches from `/external-ip`.
    wan_address: bool,
    /// How many floating players may be open at once (Settings > Proxy's "Max Concurrent
    /// Players"), 0 for no limit.
    player_limit: i64,
    /// How wide pages' content may grow (Settings > General's `content_width`), app-wide.
    content_width: String,
    /// The sidebar's order and visibility (Settings > Navigation), `null` for the default.
    nav_layout: Option<settings::navigation::NavLayout>,
    /// The AI Copilot's chat, while the user may use it (`null` otherwise).
    copilot: Option<copilot::CopilotProps>,
    /// The sidebar entries' counts by `href`, only those with something going on.
    nav_badges: std::collections::BTreeMap<String, u64>,
    /// The pages the user can't open, by `href`, which the sidebar, search and user menu leave out.
    unavailable_pages: Vec<String>,
    /// What a missing or broken image shows instead.
    placeholders: Placeholders,
}

/// Settings > General's content width when none is saved: wide enough for the tables.
pub(crate) const DEFAULT_CONTENT_WIDTH: &str = "screen-2xl";

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        let user: Option<User> = request.user().await?;
        let settings = match &user {
            Some(_) => Some(crate::support::settings::GeneralSettings::load().await?),
            None => None,
        };
        let locale = user
            .as_ref()
            .and_then(|user| user.locale.clone())
            .filter(|locale| !locale.is_empty())
            .unwrap_or_else(|| laravel::config().app.locale.clone());
        Ok(Shared {
            name: "M3U Editor".to_owned(),
            version: crate::support::version::version(),
            repository: crate::support::version::editor().repo.clone(),
            support_url: Some(crate::support::version::editor().support_url.clone()),
            user: user.as_ref().map(AuthUser::from),
            locale,
            impersonating: laravel_impersonate::ImpersonateManager::is_impersonating(request.session()?),
            auto_login: crate::config::auto_login(),
            table_preferences: match &user {
                Some(user) => account::table_preferences::for_user(user.id).await?,
                None => Default::default(),
            },
            must_change_password: user
                .as_ref()
                .is_some_and(|user| user.must_change_password && account::auth::manages_password(user)),
            queue_indicator: match (&user, &settings) {
                (Some(user), Some(settings)) if user.is_admin => settings.bool("show_queue_indicator", true),
                _ => false,
            },
            player_limit: settings
                .as_ref()
                .and_then(|settings| settings.value("max_concurrent_floating_players"))
                .filter(|value| crate::support::json::truthy(value))
                .map_or(0, crate::support::json::int)
                .max(0),
            wan_address: settings
                .as_ref()
                .is_some_and(|settings| settings.bool("output_wan_address", false)),
            content_width: settings
                .as_ref()
                .and_then(|settings| settings.string("content_width"))
                .unwrap_or_else(|| DEFAULT_CONTENT_WIDTH.to_owned()),
            nav_layout: settings.as_ref().and_then(settings::navigation::NavLayout::stored),
            copilot: match (&user, &settings) {
                (Some(user), Some(settings)) => copilot::props(user, settings),
                _ => None,
            },
            nav_badges: match &user {
                Some(user) => nav_badges::for_user(user).await?,
                None => Default::default(),
            },
            unavailable_pages: match &user {
                Some(user) => nav_access::unavailable(user)
                    .await?
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                None => Vec::new(),
            },
            placeholders: Placeholders::from_settings(settings.as_ref()),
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
