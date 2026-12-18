use std::sync::Arc;

use laravel::auth::Auth;
use laravel::db::col;
use laravel::hash::{self, Password};
use laravel::http::{Next, middleware};
use laravel::inertia;
use laravel::model::update;
use laravel::prelude::*;
use laravel::validation::{Field as InputField, InvalidInput, RuleError, Validate, ValidationRule};
use laravel_fortify::actions::{
    AttemptToAuthenticate, EnsureLoginIsNotThrottled, FAILED, PrepareAuthenticatedSession,
    RedirectIfTwoFactorAuthenticatable,
};
use laravel_fortify::contracts::{BoxFuture, UpdatesUserPasswords, UpdatesUserProfileInformation};
use laravel_fortify::{
    Feature, Features, FortifyConfig, FortifyServiceProvider, LoginNext, LoginRequest, LoginStep, ResponseKind,
    TwoFactorOptions,
};
use laravel_rust_wayfinder::Page;

use crate::http::handlers::ui::resource::toast;
use crate::models::User;

/// The sign-in form.
#[derive(Page)]
#[page("auth/Login")]
pub struct Login {
    /// Where the form posts: its own path (`LOGIN_PATH`).
    action: String,
    /// The SSO button, with OIDC on.
    oidc: Option<OidcLogin>,
}

/// The OIDC sign-in's part of the page (`Login` and `oidc-login-button`).
#[laravel_rust_wayfinder::typescript]
#[derive(serde::Serialize)]
pub struct OidcLogin {
    /// `OIDC_BUTTON_LABEL`.
    label: String,
    /// `OIDC_HIDE_LOGIN_FORM`, unless the URL has `?local`.
    hide_form: bool,
    /// Why the last SSO sign-in failed.
    error: Option<String>,
}

/// The two-factor challenge, after a password for a user with two-factor authentication.
#[derive(Page)]
#[page("auth/TwoFactorChallenge")]
pub struct TwoFactorChallenge {}

/// Asks for the password again before a sensitive change (Fortify's `password.confirm`).
#[derive(Page)]
#[page("auth/ConfirmPassword")]
pub struct ConfirmPassword {}

/// `config/fortify.php`: what the panel offered (two-factor authentication, confirmed and behind
/// the password, plus the profile's password and information updates), signing in at
/// `LOGIN_PATH` by username or email. `AUTO_LOGIN` turns two-factor authentication off, as the
/// panel left its multi-factor authentication out.
pub fn configure(fortify: &mut FortifyConfig, editor: &crate::config::editor::Editor) {
    fortify.username = "login".to_owned();
    fortify.home = "/".to_owned();
    fortify.paths.login = Some(format!("/{}", editor.login_path()));
    fortify.features = vec![Feature::UpdateProfileInformation, Feature::UpdatePasswords];
    if !crate::config::flag(editor.auto_login.as_deref(), false) {
        fortify.features.push(Feature::TwoFactorAuthentication(
            TwoFactorOptions::new().confirm(true).confirm_password(true),
        ));
    }
}

/// Fortify, with the UI's pages, the editor's sign-in rules and the profile's actions.
pub fn fortify() -> FortifyServiceProvider<User> {
    FortifyServiceProvider::<User>::new()
        .ignore_migrations()
        .login_view_using(login_page)
        .two_factor_challenge_view_using(|_| Ok(TwoFactorChallenge {}.render().into_response()))
        .confirm_password_view_using(|_| Ok(ConfirmPassword {}.render().into_response()))
        .authenticate_using(|request| {
            let login = laravel_fortify::input::string(request, "login").unwrap_or_default();
            let password = Password::from(laravel_fortify::input::string(request, "password").unwrap_or_default());
            async move { credentials_user(&login, &password).await }
        })
        .authenticate_through(|_| login_steps())
        .update_user_profile_information_using(UpdateProfile)
        .update_user_passwords_using(UpdatePassword)
        .respond_with(ResponseKind::Logout, |_, _| {
            inertia::clear_history()?;
            Ok(Redirect::to(format!("/{}", crate::config::login_path())).into_response())
        })
        .respond_with(ResponseKind::ProfileInformationUpdated, |_, _| back_with_toast("Saved"))
        .respond_with(ResponseKind::PasswordUpdate, |_, _| {
            back_with_toast("Password updated successfully")
        })
        .respond_with(ResponseKind::TwoFactorConfirmed, |_, _| {
            back_with_toast("Two-factor authentication is on")
        })
        .respond_with(ResponseKind::TwoFactorDisabled, |_, _| {
            back_with_toast("Two-factor authentication is off")
        })
        .respond_with(ResponseKind::RecoveryCodesGenerated, |_, _| {
            back_with_toast("New recovery codes generated")
        })
}

fn back_with_toast(message: &str) -> laravel::Result<Response> {
    toast("success", message, None)?;
    Ok(Redirect::back().into_response())
}

/// The sign-in page, at `LOGIN_PATH`. With OIDC on it adds the SSO button, may hide the form
/// (`OIDC_HIDE_LOGIN_FORM`, which also turns password sign-in off) and goes straight to the issuer
/// (`OIDC_AUTO_REDIRECT`), unless the URL has `?local` or the last SSO sign-in failed. Unlike the
/// panel's, `?local` doesn't bring a hidden form back.
fn login_page(request: &Request) -> laravel::Result<Response> {
    let oidc = if crate::config::oidc_enabled() {
        let config = crate::config::oidc();
        let local = request
            .uri()
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair.split('=').next() == Some("local")));
        let error: Option<String> = request.session()?.get("oidc_error");
        if config.auto_redirect && !local && error.is_none() {
            return Ok(Redirect::to("/auth/oidc/redirect").into_response());
        }
        Some(OidcLogin {
            label: config.button_label,
            hide_form: config.hide_login_form,
            error,
        })
    } else {
        None
    };
    Ok(Login {
        action: format!("/{}", crate::config::login_path()),
        oidc,
    }
    .render()
    .into_response())
}

/// Fortify's login pipeline, with the editor's message for a wrong login or password.
fn login_steps() -> Vec<Arc<dyn LoginStep<User>>> {
    let mut steps: Vec<Arc<dyn LoginStep<User>>> = vec![
        Arc::new(FailedLoginMessage),
        Arc::new(PasswordSignInEnabled),
        Arc::new(EnsureLoginIsNotThrottled),
    ];
    if Features::enabled(Features::TWO_FACTOR_AUTHENTICATION) {
        steps.push(Arc::new(RedirectIfTwoFactorAuthenticatable));
    }
    steps.push(Arc::new(AttemptToAuthenticate));
    steps.push(Arc::new(PrepareAuthenticatedSession));
    steps
}

/// Refuses every password while `OIDC_HIDE_LOGIN_FORM` is on, so an SSO-only install can't be
/// signed in to with a local account's password (the default administrator's `admin`, say) by
/// posting the form it hides. A locked-out admin signs in again from the container
/// (`OIDC_HIDE_LOGIN_FORM` off, or `app:reset-password` once SSO works).
struct PasswordSignInEnabled;

impl LoginStep<User> for PasswordSignInEnabled {
    fn handle<'a>(
        &'a self,
        request: LoginRequest<User>,
        next: LoginNext<'a, User>,
    ) -> BoxFuture<'a, laravel::Result<Response>> {
        Box::pin(async move {
            if crate::config::oidc_enabled() && crate::config::oidc().hide_login_form {
                return Err(InvalidInput::new()
                    .with(
                        "login",
                        crate::support::lang::get("Password sign-in is turned off. Sign in with SSO."),
                    )
                    .into());
            }
            next.run(request).await
        })
    }
}

/// Filament's "Invalid login or password" in place of Laravel's `auth.failed`
/// (`Login::throwFailureValidationException()`).
struct FailedLoginMessage;

impl LoginStep<User> for FailedLoginMessage {
    fn handle<'a>(
        &'a self,
        request: LoginRequest<User>,
        next: LoginNext<'a, User>,
    ) -> BoxFuture<'a, laravel::Result<Response>> {
        Box::pin(async move {
            next.run(request).await.map_err(|error| {
                if error.downcast_ref::<InvalidInput>() == Some(&InvalidInput::new().with("login", FAILED)) {
                    InvalidInput::new()
                        .with(
                            "login",
                            crate::support::lang::get("Invalid login or password. Please try again."),
                        )
                        .into()
                } else {
                    error
                }
            })
        })
    }
}

/// An email address, as `FILTER_VALIDATE_EMAIL` decides which column a login names.
#[derive(Validate)]
struct EmailLogin {
    #[validate(email)]
    login: String,
}

/// The user a login and password name (`Login::getCredentialsFromFormData()`): by email
/// address when the login is one, else by username (`name`), compared as stored.
async fn credentials_user(login: &str, password: &Password) -> laravel::Result<Option<User>> {
    let by_email = (EmailLogin {
        login: login.to_owned(),
    })
    .validate()
    .await
    .is_ok();
    let query = if by_email {
        User::query().filter(User::email.eq(login))
    } else {
        User::query().filter(User::name.eq(login))
    };
    let user = query.order_by(col("id").asc()).first().await?;
    Ok(match user {
        Some(user) if hash::check(password, &user.password).await => Some(user),
        _ => None,
    })
}

#[laravel::input]
#[validate(anyone)]
struct ProfileInformation {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email, not_regex(r"[<>]"), max_length(255), unique(User::email, ignore = user))]
    email: String,
}

/// The profile's name and email (Filament's `EditProfile`).
pub struct UpdateProfile;

impl UpdatesUserProfileInformation<User> for UpdateProfile {
    async fn update(&self, user: &User, request: &Request) -> laravel::Result<()> {
        let input: ProfileInformation = request.validate().await?;
        let mut user = user.clone();
        update!(user {
            name: input.name,
            email: input.email,
        })
        .await?;
        crate::http::handlers::ui::admin::users::stamp(user.id, false).await
    }
}

#[laravel::input]
#[validate(anyone)]
struct NewPassword {
    #[validate(required, password, confirmed, CommonPassword)]
    password: Password,
}

/// The passwords `EditProfile` and `ForcePasswordChange` turn down.
struct CommonPassword;

impl ValidationRule for CommonPassword {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(password) = field.value.and_then(|value| value.as_str()) else {
            return Ok(());
        };
        if ["admin", "password", "12345678", "123456789", "qwerty123"].contains(&password.to_lowercase().as_str()) {
            return Err(field.reject("Please choose a more secure password."));
        }
        Ok(())
    }
}

/// A new password, from the profile or the forced change after sign-in, which it satisfies
/// (`EditProfile::afterSave()`, `ForcePasswordChange::save()`). OIDC and `AUTO_LOGIN` users sign
/// in elsewhere, so the profile offers them no password.
pub struct UpdatePassword;

impl UpdatesUserPasswords<User> for UpdatePassword {
    async fn update(&self, user: &User, request: &Request) -> laravel::Result<()> {
        if !manages_password(user) {
            return Err(laravel::abort(403));
        }
        let input: NewPassword = request.validate().await?;
        let mut user = user.clone();
        update!(user {
            password: &input.password,
            must_change_password: false,
        })
        .await?;
        crate::http::handlers::ui::admin::users::stamp(user.id, false).await
    }
}

/// Whether the user's password is the editor's to change.
pub fn manages_password(user: &User) -> bool {
    user.oidc_id.is_none() && !crate::config::auto_login()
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

pub(crate) async fn auto_login_user() -> laravel::Result<Option<User>> {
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
