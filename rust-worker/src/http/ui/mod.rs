//! The UI: Inertia pages (React, shadcn/ui) taking over from the editor's Filament panel at the
//! same paths, resource by resource. Until a page is ported, its path shows that it isn't
//! available yet.

pub(crate) mod auth;
mod backups;
mod build;
mod dashboard;
mod lang;
mod not_ported;
pub mod resource;

use laravel::auth::{Authenticate, RedirectIfAuthenticated};
use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::inertia::{self, Props, RootPage};
use laravel::prelude::*;
use laravel::view::Html;
use laravel_rust_wayfinder::{SharedProps, typescript};
use serde::Serialize;

use crate::models::User;

/// The UI's routes, in the `web` group (session, CSRF, Inertia).
pub fn routes(route: &mut Router) {
    let login = format!("/{}", crate::config::login_path());
    route.middleware(RedirectIfAuthenticated).group(|route| {
        route.get(&login, auth::show);
        route.post(&login, auth::store);
    });
    route.get("/handoff/{token}", auth::from_panel);
    route.get("/build/{*path}", build::show);
    route.get("/lang/{file}", lang::show);
    route.middleware(auth::hide_sign_in).group(|route| {
        route.middleware(Authenticate).group(|route| {
            route.post("/logout", auth::destroy);
            route.get("/", dashboard::show);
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
