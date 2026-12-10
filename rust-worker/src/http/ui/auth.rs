use laravel::auth::Auth;
use laravel::db::col;
use laravel::hash::{self, Password};
use laravel::http::{Next, middleware};
use laravel::inertia::Inertia;
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit};
use laravel::validation::{ValidRequest, Validate, invalid};
use laravel_rust_wayfinder::Page;

use super::dashboard;
use crate::models::User;

/// The sign-in form.
#[derive(Page)]
#[page("auth/Login")]
pub struct Login {
    /// Where the form posts: its own path (`LOGIN_PATH`).
    action: String,
}

/// The sign-in page, at `LOGIN_PATH`. With OIDC on, the panel's page signs users in (with its
/// SSO button, auto-redirect and hidden form), then hands them back here.
#[laravel::auth::page(login)]
pub async fn show() -> laravel::Result<Response> {
    if crate::config::oidc_enabled() {
        return Ok(Redirect::to("/prev/to-ui").into_response());
    }
    Ok(Login {
        action: format!("/{}", crate::config::login_path()),
    }
    .render()
    .into_response())
}

#[laravel::input]
#[validate(anyone)]
pub struct Credentials {
    /// A username or an email address (the editor's `Login::getCredentialsFromFormData()`),
    /// compared as stored (no lowercasing).
    #[validate(required)]
    login: String,
    #[validate(required)]
    password: Password,
    #[serde(default)]
    remember: bool,
}

/// Signs the user in, five failed attempts a minute per login and address (Filament's login
/// allows five a minute).
pub async fn store(auth: Auth<User>, login: ValidRequest<Credentials>) -> laravel::Result<Redirect> {
    let limit = Limit::per_minute(5);
    let key = format!("ui-login:{}|{}", login.login.to_lowercase(), login.request().ip());
    rate_limit::check(&key, limit).await??;

    let Some(user) = credentials_user(&auth, &login.login, &login.password).await? else {
        rate_limit::hit(&key, limit).await?;
        invalid!(login => crate::support::lang::get("Invalid login or password. Please try again."));
    };
    if user.app_authentication_secret.is_some() {
        // Two-factor sign-in comes with the profile pages; until then the panel signs these
        // users in
        invalid!(login => crate::support::lang::get(
            "Two-factor sign-in isn't available here yet. Sign in at /prev/login instead."
        ));
    }
    rate_limit::clear(&key).await?;
    auth.login(&user).remember(login.remember).await?;

    Ok(Redirect::intended(dashboard::show, ()))
}

/// An email address, as `FILTER_VALIDATE_EMAIL` decides which column a login names.
#[derive(Validate)]
struct EmailLogin {
    #[validate(email)]
    login: String,
}

/// The user a login and password name: by email address when the login is one, else by
/// username (`name`).
async fn credentials_user(auth: &Auth<User>, login: &str, password: &Password) -> laravel::Result<Option<User>> {
    if (EmailLogin {
        login: login.to_owned(),
    })
    .validate()
    .await
    .is_ok()
    {
        return auth.validate(login, password).await;
    }
    let user = User::query()
        .filter(User::name.eq(login))
        .order_by(col("id").asc())
        .first()
        .await?;
    Ok(match user {
        Some(user) if hash::check(password, &user.password).await => Some(user),
        _ => None,
    })
}

/// Signs the user out here, then in the panel too (`/prev/handoff/{token}/sign-out`), which
/// comes back to the sign-in page.
pub async fn destroy(auth: Auth<User>, inertia: Inertia) -> laravel::Result<Redirect> {
    let user_id = auth.id().await?;
    auth.logout().await?;
    inertia.clear_history();
    Ok(match user_id {
        Some(user_id) => Redirect::to(format!("/prev/handoff/{}/sign-out", handoff_token(user_id).await)),
        None => Redirect::to(format!("/{}", crate::config::login_path())),
    })
}

/// Signs in the user the panel handed over (`UiHandoffController::toUi()`), then goes on to the
/// page they wanted.
pub async fn from_panel(auth: Auth<User>, Params(token): Params<String>) -> laravel::Result<Redirect> {
    let user_id = crate::support::php_cache::pull(&format!("ui-handoff-in:{token}"))
        .await
        .map(|value| crate::support::json::int(&value));
    if let Some(user_id) = user_id
        && let Some(user) = User::query().find(user_id).await?
    {
        auth.login(&user).await?;
    }
    Ok(Redirect::intended(dashboard::show, ()))
}

/// `DashboardMiddleware`: with `REDIRECT_GUEST_TO_LOGIN` off, a guest is sent to `/not-found`
/// rather than to the sign-in page, so its path stays private.
#[middleware]
pub async fn hide_sign_in(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    if !crate::config::redirect_guest_to_login() && !auth.check().await? {
        return Ok(Redirect::to("/not-found").into_response());
    }
    Ok(next.run(request).await)
}

/// A one-time token (a minute long) the panel trades for this user, so moving between the UI
/// and the panel (`UiHandoffController`) keeps them signed in, or signs them out of both.
pub(super) async fn handoff_token(user_id: i64) -> String {
    let token = laravel::str::random(40);
    crate::support::php_cache::put(&format!("ui-handoff:{token}"), &serde_json::json!(user_id), 60).await;
    token
}

/// `AutoLoginMiddleware`: with `AUTO_LOGIN` on, guests are signed in as the `AUTO_LOGIN_EMAIL`
/// user, else the first admin.
#[middleware]
pub async fn auto_login(auth: Auth<User>, request: Request, next: Next) -> laravel::Result<Response> {
    if crate::config::auto_login()
        && !auth.check().await?
        && let Some(user) = auto_login_user().await?
    {
        auth.login(&user).await?;
    }
    Ok(next.run(request).await)
}

async fn auto_login_user() -> laravel::Result<Option<User>> {
    let by_email = User::query()
        .filter(col("email").eq(crate::config::auto_login_email()))
        .first()
        .await?;
    if by_email.is_some() {
        return Ok(by_email);
    }
    User::query()
        .filter(col("is_admin").eq(true))
        .order_by(col("id").asc())
        .first()
        .await
}
