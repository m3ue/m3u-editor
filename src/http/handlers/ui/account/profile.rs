//! The signed-in user's profile (Filament's `EditProfile`): their name and email, their
//! password, and two-factor authentication, which Fortify's routes save.

use laravel::auth::{Auth, Authenticated};
use laravel::http::{Next, middleware};
use laravel::prelude::*;
use laravel_fortify::{Features, TwoFactorAuthenticatable};
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use crate::models::User;

/// The profile form.
#[derive(Page)]
#[page("profile/Edit")]
pub struct Edit {
    /// The user's name (not `name`, the shared app name the sidebar shows).
    user_name: String,
    email: String,
    /// Whether the editor manages the user's password: not for OIDC users, nor with
    /// `AUTO_LOGIN` (both sign in elsewhere).
    manages_password: bool,
    /// Two-factor authentication, gone with `AUTO_LOGIN`.
    two_factor: Option<TwoFactor>,
}

/// Where the user's two-factor authentication stands.
#[typescript]
#[derive(Serialize)]
pub struct TwoFactor {
    /// Set up and confirmed: sign-in asks for a code.
    enabled: bool,
    /// Set up, but waiting for a code from the authenticator app to confirm it.
    pending: bool,
}

pub async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let two_factor = Features::enabled(Features::TWO_FACTOR_AUTHENTICATION).then(|| TwoFactor {
        enabled: user.has_enabled_two_factor_authentication(),
        pending: user.two_factor_secret().is_some() && !user.two_factor_confirmed(),
    });
    Ok(Edit {
        manages_password: crate::http::handlers::ui::account::auth::manages_password(&user),
        user_name: user.name,
        email: user.email,
        two_factor,
    }
    .render())
}

/// The language the user picked.
#[laravel::input]
#[validate(anyone)]
pub struct LocaleInput {
    #[validate(required, one_of(["en", "fr", "de", "es", "zh_CN"]), label = "Language")]
    locale: String,
}

/// The user menu's language switcher: the pick is kept on the user (`PersistUserLocale`).
pub async fn update_locale(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<LocaleInput>,
) -> laravel::Result<Redirect> {
    let mut user = user;
    laravel::model::update!(user {
        locale: Some(input.locale)
    })
    .await?;
    Ok(Redirect::back())
}

/// The signed-in user's requests translate in the language they picked (the client's
/// translations follow it too), rather than the app locale, and so do the jobs they queue.
#[middleware]
pub async fn translate_in_user_locale(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    let locale = auth
        .user()
        .await?
        .and_then(|user| user.locale)
        .filter(|locale| crate::http::handlers::ui::lang::file(locale).is_some());
    if let Some(locale) = locale {
        laravel::lang::set_locale(locale);
    }
    Ok(next.run(request).await)
}
