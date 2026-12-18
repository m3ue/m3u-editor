//! Signing in with OIDC (`OidcController`, over `kovah/laravel-socialite-oidc`): the `oidc` social
//! login driver, whose endpoints come from the issuer's discovery document, and the redirect and
//! callback routes.

use std::sync::RwLock;

use laravel::auth::Auth;
use laravel::auth::social::{self, Driver, Email, Profile, Provider, Tokens};
use laravel::db::{self, Values, col};
use laravel::hash::Password;
use laravel::http::client;
use laravel::model::{create, update};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::http::handlers::ui::admin::users;
use crate::http::handlers::ui::dashboard;
use crate::models::User;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// The provider's name, the `{provider}` of `/auth/oidc/*` and the prefix of `OIDC_CLIENT_ID`.
const PROVIDER: &str = "oidc";

/// The issuer's endpoints, read from its discovery document before each login step, since the
/// driver's URL methods can't fetch it themselves.
static ENDPOINTS: RwLock<Option<Endpoints>> = RwLock::new(None);

#[derive(Clone, Default)]
struct Endpoints {
    authorization: String,
    token: String,
    user_info: String,
}

/// The `oidc` driver: the provider's default scopes (`openid`, `email`, `profile`) merged with
/// `OIDC_SCOPES`, as Socialite merges them.
pub struct Oidc {
    scopes: Vec<&'static str>,
}

impl Oidc {
    pub fn new(config: &laravel::config::Config) -> Self {
        let mut scopes = vec!["openid", "email", "profile"];
        for scope in config.section::<crate::config::editor::Editor>().oidc().scopes {
            if !scopes.contains(&scope.as_str()) {
                // Built once, when the application starts
                scopes.push(Box::leak(scope.into_boxed_str()));
            }
        }
        Self { scopes }
    }
}

fn endpoints() -> Endpoints {
    ENDPOINTS
        .read()
        .map(|endpoints| endpoints.clone().unwrap_or_default())
        .unwrap_or_default()
}

impl Driver for Oidc {
    fn authorize_url(&self) -> String {
        endpoints().authorization
    }

    fn token_url(&self) -> String {
        endpoints().token
    }

    fn scopes(&self) -> &[&str] {
        &self.scopes
    }

    /// `user()`: the ID token's claims, or the user info endpoint's when the token has no email.
    async fn user(&self, tokens: &Tokens<'_>) -> Result<Profile, social::Error> {
        let mut claims = tokens.id_token()?;
        let has_email = claims
            .get("email")
            .and_then(Value::as_str)
            .is_some_and(|email| !email.is_empty());
        if !has_email {
            claims = tokens.user_info(endpoints().user_info).await?.raw;
            if claims.get("email").and_then(Value::as_str).is_none_or(str::is_empty) {
                return Err(social::Error::Provider("JWT: User has no email.".to_owned()));
            }
        }
        let text = |key: &str| claims.get(key).and_then(Value::as_str).map(str::to_owned);
        let id = match claims.get("sub") {
            Some(Value::String(sub)) => sub.clone(),
            Some(Value::Number(sub)) => sub.to_string(),
            _ => String::new(),
        };
        Ok(Profile {
            id,
            name: text("name"),
            nickname: text("nickname"),
            // Socialite's OIDC user leaves the avatar unmapped
            avatar: None,
            email: text("email").map(|address| Email {
                address,
                verified: claims.get("email_verified").and_then(Value::as_bool).unwrap_or(false),
            }),
            raw: claims,
        })
    }
}

/// `getOpenIdConfig()`: fetches the discovery document into [`ENDPOINTS`].
async fn discover() -> laravel::Result<()> {
    let base = crate::config::oidc().issuer_url;
    let url = format!("{}/.well-known/openid-configuration", base.trim_end_matches('/'));
    let failed =
        |error: String| laravel::Error::msg(format!("Unable to get the OIDC configuration from {url}: {error}"));
    let document: Value = client::get(&url)
        .send()
        .await
        .and_then(|response| response.json())
        .map_err(|error| failed(error.to_string()))?;
    let endpoint = |key: &str| document.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let endpoints = Endpoints {
        authorization: endpoint("authorization_endpoint"),
        token: endpoint("token_endpoint"),
        user_info: endpoint("userinfo_endpoint"),
    };
    if let Ok(mut current) = ENDPOINTS.write() {
        *current = Some(endpoints);
    }
    Ok(())
}

/// The sign-in page, with an `oidc_error` for it to show.
fn back_to_login(session: &Session, error: &str) -> Redirect {
    session.flash("oidc_error", error);
    Redirect::to(format!("/{}", crate::config::login_path()))
}

/// `OidcController::redirect()`: sends the user to the issuer.
pub async fn redirect() -> laravel::Result<Redirect> {
    laravel::abort_if(!crate::config::oidc_enabled(), 404)?;
    discover().await?;
    social::redirect(Provider::new(PROVIDER))
}

/// `OidcController::callback()`: finds the user by their OIDC identity, then email, then name
/// (linking the identity), or creates them, and signs them in.
pub async fn callback(auth: Auth<User>, session: Session) -> laravel::Result<Redirect> {
    laravel::abort_if(!crate::config::oidc_enabled(), 404)?;
    // Without the endpoints the token exchange fails, and the sign-in with it
    if let Err(error) = discover().await {
        tracing::error!(error = %error, "OIDC authentication failed");
    }
    let profile = match social::user(Provider::new(PROVIDER)).await {
        Ok(profile) => profile,
        Err(error) => {
            tracing::error!(error = %error, "OIDC authentication failed");
            return Ok(back_to_login(&session, "Authentication failed. Please try again."));
        }
    };

    let Some(email) = profile
        .email
        .as_ref()
        .map(|email| email.address.clone())
        .filter(|email| !email.is_empty())
    else {
        tracing::warn!(oidc_id = profile.id, "OIDC user has no email address");
        return Ok(back_to_login(
            &session,
            "Your SSO account does not have an email address.",
        ));
    };
    let name = profile.name.clone().filter(|name| !name.is_empty() && name != "0");

    let mut user = User::query().filter(col("oidc_id").eq(&profile.id)).first().await?;
    if user.is_none() {
        user = User::query().filter(col("email").eq(&email)).first().await?;
    }
    if user.is_none()
        && let Some(name) = &name
    {
        user = User::query().filter(col("name").eq(name)).first().await?;
    }

    // A match by email or name only shares that identity, so an account already linked to
    // another one isn't taken over
    if let Some(user) = &user
        && user
            .oidc_id
            .as_deref()
            .is_some_and(|linked| !linked.is_empty() && linked != profile.id)
    {
        tracing::warn!(
            oidc_id = profile.id,
            matched_user_id = user.id,
            "OIDC login denied: matched account is already linked to a different identity"
        );
        return Ok(back_to_login(
            &session,
            "This account is already linked to a different SSO identity. Contact your administrator.",
        ));
    }

    let user = match user {
        Some(mut user) => {
            if user.oidc_id.as_deref().is_none_or(str::is_empty) {
                update!(user {
                    oidc_id: Some(profile.id.clone())
                })
                .await?;
            }
            // Only the email syncs: the name is the Xtream API username. An email another account
            // holds stays put, rather than failing the sign-in on the unique index.
            let taken = User::query()
                .filter(col("email").eq(&email))
                .filter(col("id").ne(user.id))
                .exists()
                .await?;
            if taken {
                tracing::warn!(
                    user_id = user.id,
                    "OIDC email not synced: another account already uses it"
                );
            } else {
                update!(user { email: email.clone() }).await?;
            }
            users::stamp(user.id, false).await?;
            user
        }
        None if crate::config::oidc().auto_create_users => {
            let local_part = email.split('@').next().unwrap_or_default().to_owned();
            let user = create!(User {
                name: name.unwrap_or(local_part),
                email: email.clone(),
                avatar_url: None,
                password: &Password::from(laravel::str::random(64)),
                remember_token: None,
                app_authentication_secret: None,
                two_factor_secret: None,
                two_factor_recovery_codes: None,
                two_factor_confirmed_at: None,
                oidc_id: Some(profile.id.clone()),
                permissions: None,
                must_change_password: false,
                is_admin: false,
                locale: None,
            })
            .await?;
            let timezone = GeneralSettings::load().await?.timezone();
            let now = app_time::to_second(app_time::now(&timezone))
                .to_zoned_datetime(TimeZone::UTC)
                .datetime();
            db::table("users")
                .filter(col("id").eq(user.id))
                .update(
                    Values::new()
                        .set("email_verified_at", now)
                        .set("created_at", now)
                        .set("updated_at", now),
                )
                .await?;
            user
        }
        None => {
            tracing::warn!(email, "OIDC login denied: no matching user and auto-create disabled");
            return Ok(back_to_login(
                &session,
                "No account found for this email. Contact your administrator.",
            ));
        }
    };

    auth.login(&user).remember(true).await?;
    session.regenerate()?;
    Ok(Redirect::intended(dashboard::show, ()))
}
