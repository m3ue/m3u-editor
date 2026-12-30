use std::fmt;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use http::request::Parts;
use laravel_core::auth::{Code, CredentialsInternals, TwoFactorSecret};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Auth, Loaded, Provider, Stateful, TOKEN_LENGTH, fingerprint, fingerprint_matches, now};
use crate::auth::events::{
    RecoveryCodeUsed, RecoveryCodesGenerated, TwoFactorChallenged, TwoFactorDisabled, TwoFactorEnabled,
    TwoFactorFailed, TwoFactorThrottled,
};
use crate::auth::{self, Authenticatable, RememberToken, TwoFactorAuthenticatable, TwoFactorUpdate};
use crate::crypt::Encrypter;
use crate::error::{Error, Result};
use crate::event::emit;
use crate::hash::Password;
use crate::lang;
use crate::rate_limit::{self, Limit, TooManyAttemptsInternals as _};
use crate::session::SessionInternals as _;
use crate::str::try_random;
use crate::time::Timestamp;
use crate::validation::InvalidInput;

pub(super) const SETUP: &str = "auth.two_factor_setup";
pub(super) const CHALLENGE: &str = "auth.two_factor_challenge";

/// A login that needs a second factor. Return this error with `?` to redirect the browser
/// to the challenge page or send `{"two_factor":true}` to a JSON client.
#[derive(Debug, thiserror::Error)]
#[error("Two-factor authentication is required.")]
pub struct TwoFactorRequired;

#[derive(Serialize, Deserialize)]
struct Challenge<Id> {
    id: Id,
    fingerprint: String,
    remember: bool,
    expires: u64,
}

impl<U: Authenticatable> Auth<U> {
    pub(super) async fn begin_challenge(&self, state: &Stateful<U>, user: &U, remember: bool) -> Result<()> {
        state.session.regenerate()?;
        state.session.forget(auth::SESSION_KEY);
        self.forget_remember_cookie(state);
        self.set_user(Loaded::Guest);
        state.session.put(
            CHALLENGE,
            Challenge {
                id: user.auth_id(),
                fingerprint: fingerprint(user, state.encrypter.key()),
                remember,
                expires: now() + 600,
            },
        );
        emit(TwoFactorChallenged { user: user.clone() }).await;
        Err(Error::new(401, TwoFactorRequired))
    }
}

/// The QR code and manual key for an authenticator the user hasn't confirmed yet.
pub struct PendingTwoFactor {
    secret: String,
    account: String,
    issuer: String,
}

impl fmt::Debug for PendingTwoFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingTwoFactor").finish_non_exhaustive()
    }
}

impl PendingTwoFactor {
    /// The Base32 key for users who can't scan the QR code.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// The authenticator URL encoded in the QR code.
    #[must_use]
    pub fn otpauth_url(&self) -> String {
        const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
        let issuer = utf8_percent_encode(&self.issuer, COMPONENT);
        let account = utf8_percent_encode(&self.account, COMPONENT);
        format!(
            "otpauth://totp/{issuer}:{account}?secret={}&issuer={issuer}",
            self.secret
        )
    }

    /// Renders the setup QR code as an SVG.
    ///
    /// # Errors
    ///
    /// Fails when the application name and account make the URL too long for a QR code.
    pub fn qr_code_svg(&self) -> Result<String> {
        Ok(qrcode::QrCode::new(self.otpauth_url())?
            .render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(192, 192)
            .build())
    }
}

#[derive(Serialize, Deserialize)]
struct Setup {
    account: String,
    secret: TwoFactorSecret,
}

/// The current code, or `None` if the test response's session has no pending setup.
///
/// # Errors
///
/// Fails if the pending setup can't be decrypted.
pub fn pending_two_factor_code(
    session: &Map<String, Value>,
    encrypter: &Encrypter,
    now: Timestamp,
) -> Result<Option<String>> {
    let Some(encrypted) = crate::http::input::get(session, SETUP).and_then(Value::as_str) else {
        return Ok(None);
    };

    let setup: Setup = encrypter.decrypt(encrypted)?;
    Ok(Some(setup.secret.code_at(now)))
}

/// Manages two-factor authentication and completes a challenged login on a `web` route.
/// Protect setup, recovery codes, and removal with [`RequirePassword`](auth::RequirePassword).
///
/// ```no_run
/// use laravel::auth::{TwoFactor, TwoFactorAuthenticatable};
/// use laravel::hash::Password;
///
/// async fn challenge<U: TwoFactorAuthenticatable>(two_factor: TwoFactor<U>, code: Password) -> laravel::Result<()> {
///     let user = two_factor.challenge(&code).await?;
///     Ok(())
/// }
/// ```
pub struct TwoFactor<U: TwoFactorAuthenticatable> {
    auth: Auth<U>,
}

impl<U: TwoFactorAuthenticatable> fmt::Debug for TwoFactor<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TwoFactor").finish_non_exhaustive()
    }
}

impl<U: TwoFactorAuthenticatable, S: Send + Sync> FromRequestParts<S> for TwoFactor<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        Ok(Self {
            auth: Auth::of(parts).await?,
        })
    }
}

impl<U: TwoFactorAuthenticatable> TwoFactor<U> {
    /// The user waiting to complete login, or `None` if the challenge is absent, expired,
    /// or invalidated by a change of password or authenticator.
    ///
    /// # Errors
    ///
    /// Fails if the provider can't look up the user.
    pub async fn challenged_user(&self) -> Result<Option<U>> {
        Ok(self.challenged().await?.map(|(user, _)| user))
    }

    async fn challenged(&self) -> Result<Option<(U, bool)>> {
        let state = self.auth.stateful("two_factor")?;
        let Some(challenge) = state.session.get::<Challenge<U::Id>>(CHALLENGE) else {
            return Ok(None);
        };
        if now() < challenge.expires
            && let Some(user) = state.provider.find(&challenge.id).await?
            && user.has_two_factor()
            && fingerprint_matches(state, &user, &challenge.fingerprint)
        {
            return Ok(Some((user, challenge.remember)));
        }
        state.session.forget(CHALLENGE);
        state
            .session
            .flash("status", lang::get!("Your login has expired. Please log in again."));
        Ok(None)
    }

    /// Consumes an authenticator or recovery code and completes the login, including "remember me".
    ///
    /// # Errors
    ///
    /// A missing or expired challenge requires a fresh login. Invalid codes and throttled
    /// attempts return errors on `code`. Cache, provider, and session errors propagate.
    pub async fn challenge(&self, code: &Password) -> Result<U> {
        let (user, remember) = self.challenged().await?.ok_or_else(auth::unauthenticated)?;
        let state = self.auth.stateful("two_factor")?;
        let user = consume(&*state.provider, &user, code).await?;
        state.session.forget(CHALLENGE);
        self.auth.complete_login(state, &user, remember).await?;
        Ok(user)
    }

    /// Verifies an authenticator or recovery code for `user` without a browser session, such as
    /// when issuing an API token for a mobile app.
    ///
    /// Uses the same per-account rate limit and replay protection as [`challenge`](Self::challenge),
    /// persists the updated credentials through the user provider, and returns the updated user.
    ///
    /// # Errors
    ///
    /// Invalid codes, users without two-factor authentication enabled, and throttled attempts
    /// return errors on `code`. Cache and provider errors propagate.
    pub async fn verify(&self, user: &U, code: &Password) -> Result<U> {
        let provider = self.auth.provider().await?;
        consume(&*provider, user, code).await
    }

    /// Starts setup in the session. Calling this again keeps the same key until the user
    /// confirms or cancels setup. An enrolled user keeps their existing authenticator.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if Laravel can't load the user, generate credentials, or encrypt them.
    pub async fn enable(&self) -> Result<()> {
        let user = self.user().await?;
        let state = self.auth.stateful("two_factor")?;
        if !user.has_two_factor() && !state.session.has(SETUP) {
            let setup = Setup {
                account: user.two_factor_account().to_owned(),
                secret: TwoFactorSecret::generate()?,
            };
            state.session.put(SETUP, state.encrypter.encrypt(setup)?);
        }
        Ok(())
    }

    /// Returns the setup key and QR code until the user confirms or cancels setup.
    ///
    /// # Errors
    ///
    /// Fails if the pending setup can't be decrypted.
    pub fn pending(&self) -> Result<Option<PendingTwoFactor>> {
        Ok(self.setup()?.map(|setup| PendingTwoFactor {
            secret: setup.secret.setup_key(),
            account: setup.account,
            issuer: crate::config::config().app.name.clone(),
        }))
    }

    fn setup(&self) -> Result<Option<Setup>> {
        let state = self.auth.stateful("two_factor")?;
        state
            .session
            .get::<String>(SETUP)
            .map(|encrypted| Ok(state.encrypter.decrypt(&encrypted)?))
            .transpose()
    }

    /// Enables two-factor authentication after the first code matches. Other sessions expire.
    ///
    /// # Errors
    ///
    /// Fails for guests, invalid codes, or missing setup. Cache, session, and provider errors propagate.
    pub async fn confirm(&self, code: &Password) -> Result<()> {
        let user = self.user().await?;
        let setup = self.setup()?.ok_or_else(invalid_code)?;
        let key = limit(&user, "setup").await?;
        if user.has_two_factor() {
            return Err(invalid_code());
        }
        let credentials = setup.secret.confirm(code.as_str().trim())?.ok_or_else(invalid_code)?;
        let user = self.change(&user, TwoFactorUpdate::Store(&credentials)).await?;
        rate_limit::clear(&key).await?;
        emit(TwoFactorEnabled { user: user.clone() }).await;
        emit(RecoveryCodesGenerated { user }).await;
        Ok(())
    }

    /// Replaces all eight recovery codes without changing the authenticator or logging anyone out.
    /// Does nothing for a user without an authenticator.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if Laravel can't generate or store the codes.
    pub async fn regenerate_recovery_codes(&self) -> Result<()> {
        let user = self.user().await?;
        let Some(mut credentials) = user.two_factor().cloned() else {
            return Ok(());
        };
        credentials.regenerate()?;
        let user = self.change(&user, TwoFactorUpdate::Store(&credentials)).await?;
        emit(RecoveryCodesGenerated { user }).await;
        Ok(())
    }

    /// Cancels pending setup or removes the authenticator and signs out other devices.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if the session or provider can't save the change.
    pub async fn disable(&self) -> Result<()> {
        let user = self.user().await?;
        self.auth.stateful("two_factor")?.session.forget(SETUP);
        if user.has_two_factor() {
            let token = RememberToken::from(new_token(&try_random(GENERATION_LENGTH)?)?);
            let user = self.change(&user, TwoFactorUpdate::Disable(&token)).await?;
            emit(TwoFactorDisabled { user }).await;
        }
        Ok(())
    }

    async fn user(&self) -> Result<U> {
        self.auth.user().await?.ok_or_else(auth::unauthenticated)
    }

    async fn change(&self, user: &U, update: TwoFactorUpdate<'_>) -> Result<U> {
        let state = self.auth.stateful("two_factor")?;
        let updated = state
            .provider
            .update_two_factor(user, update)
            .await?
            .ok_or_else(|| crate::abort_with(409, "Your two-factor settings changed. Please try again."))?;
        if user.has_two_factor() != updated.has_two_factor() {
            state.session.forget(SETUP);
            self.auth.start_session(state, &updated)?;
            state
                .session
                .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
            if self.auth.remember_token(state, user).is_some()
                && let Some(token) = updated.remember_token()
            {
                self.auth.queue_remember_cookie(state, &updated, token.to_owned())?;
            }
        }
        self.auth.set_user(Loaded::User(Arc::new(updated.clone())));
        Ok(updated)
    }
}

async fn consume<U: TwoFactorAuthenticatable>(provider: &dyn Provider<U>, user: &U, code: &Password) -> Result<U> {
    let key = limit(user, "login").await?;
    let Some(mut credentials) = user.two_factor().cloned() else {
        return Err(invalid_code());
    };
    let Some(used) = credentials.consume(code.as_str().trim()) else {
        return Err(failed(user).await);
    };

    let Some(user) = provider
        .update_two_factor(user, TwoFactorUpdate::Store(&credentials))
        .await?
    else {
        return Err(failed(user).await);
    };

    rate_limit::clear(&key).await?;
    if let Code::Recovery = used {
        emit(RecoveryCodeUsed {
            user: user.clone(),
            remaining: credentials.recovery_codes().len(),
        })
        .await;
    }
    Ok(user)
}

async fn failed<U: Authenticatable>(user: &U) -> Error {
    emit(TwoFactorFailed { user: user.clone() }).await;
    invalid_code()
}

fn invalid_code() -> Error {
    InvalidInput::new()
        .with(
            "code",
            lang::get!("The provided two-factor authentication code was invalid."),
        )
        .into()
}

async fn limit<U: Authenticatable>(user: &U, purpose: &str) -> Result<String> {
    let key = format!(
        "two_factor:{purpose}:{}:{}",
        std::any::type_name::<U>(),
        auth::id_string(&user.auth_id())?
    );
    if let Err(limited) = rate_limit::attempt(&key, Limit::per_minute(5)).await? {
        emit(TwoFactorThrottled {
            user: user.clone(),
            retry_after: limited.retry_after(),
        })
        .await;

        let seconds = limited.retry_after_seconds();
        let message = lang::choice!(
            seconds,
            "Too many attempts. Please try again in :seconds second.",
            "Too many attempts. Please try again in :seconds seconds.",
            seconds = seconds
        );
        return Err(Error::new(429, InvalidInput::new().with("code", message)));
    }
    Ok(key)
}

// Disabling the authenticator must not restore the fingerprint from before enrollment.
// Keep a generation in the remember token, separate from the part rotated at logout...
const GENERATION_LENGTH: usize = 20;

fn new_token(generation: &str) -> Result<String> {
    Ok(format!(
        "{generation}:{}",
        try_random(TOKEN_LENGTH - GENERATION_LENGTH - 1)?
    ))
}

fn generation<U: Authenticatable>(user: &U) -> Option<&str> {
    let (generation, _) = user.remember_token()?.split_once(':')?;
    (generation.len() == GENERATION_LENGTH).then_some(generation)
}

pub(super) fn identity<U: Authenticatable>(user: &U) -> &[u8] {
    match user.two_factor() {
        Some(credentials) => credentials.identity(),
        None => generation(user).unwrap_or_default().as_bytes(),
    }
}

pub(super) fn rotate_token<U: Authenticatable>(user: &U) -> Result<String> {
    match generation(user) {
        Some(generation) => new_token(generation),
        None => Ok(try_random(TOKEN_LENGTH)?),
    }
}
