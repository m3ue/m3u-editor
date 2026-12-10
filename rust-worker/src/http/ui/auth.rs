use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::inertia::Inertia;
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
use laravel::validation::{ValidRequest, invalid};
use laravel_rust_wayfinder::Page;

use super::dashboard;
use crate::models::User;

/// The sign-in form.
#[derive(Page)]
#[page("auth/Login")]
pub struct Login;

#[laravel::auth::page(login)]
pub async fn show() -> laravel::inertia::Page {
    Login.render()
}

#[laravel::input]
#[validate(anyone)]
pub struct Credentials {
    // Compared as stored, as Filament's login does (no lowercasing)
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[serde(default)]
    remember: bool,
}

/// Signs the user in, five failed attempts a minute per email and address (Filament's login
/// allows five a minute).
pub async fn store(auth: Auth<User>, login: ValidRequest<Credentials>) -> laravel::Result<Redirect> {
    let limit = Limit::per_minute(5);
    let key = format!("ui-login:{}|{}", login.email.to_lowercase(), login.request().ip());
    rate_limit::check(&key, limit).await??;

    let Some(user) = auth.validate(&login.email, &login.password).await? else {
        rate_limit::hit(&key, limit).await?;
        invalid!(email => crate::support::lang::get("These credentials do not match our records."));
    };
    if user.app_authentication_secret.is_some() {
        // Two-factor sign-in comes with the profile pages; until then the panel signs these
        // users in
        invalid!(email => crate::support::lang::get(
            "Two-factor sign-in isn't available here yet. Sign in at /prev/login instead."
        ));
    }
    rate_limit::clear(&key).await?;
    auth.login(&user).remember(login.remember).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}

pub async fn destroy(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    auth.logout().await?;
    inertia.clear_history();
    Ok(Redirect::to("/login"))
}
