use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::FromRequestParts;
use futures_util::future::BoxFuture;
use http::request::Parts;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::{Ability, Authenticatable, ErasedGuard, Provider, Registry, ResolveProvider, SESSION_KEY};
use crate::context::Internals;
use crate::cookie::{Cookie, EncryptCookies, QueuedCookies, Removal};
use crate::crypt::{Encrypter, hmac};
use crate::error::{Error, Result};
use crate::hash::{self, MAX_PASSWORD_BYTES, Password, PasswordHash};
use crate::http::Request;
use crate::session::{Session, SessionInternals as _};
use crate::str::try_random;
use crate::type_map::TypeMap;
use crate::validation::InvalidInput;

/// The length of the remember tokens that guards generate.
const TOKEN_LENGTH: usize = 60;

/// The message a failed [`Auth::attempt`] gives the user type's login field.
const FAILED: &str = "These credentials do not match our records.";

/// The session guard's remember cookie.
const COOKIE: &str = "remember_web";

/// The session guard's settings for user type `U`: how to resolve its user provider and, when `U`
/// derives `MustVerifyEmail`, how to tell whether a user has verified their email.
pub struct Definition<U: Authenticatable> {
    pub provider: ResolveProvider<U>,
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the `unique` rule reads it")
    )]
    pub(super) id_column: &'static str,
    pub(super) verified: Option<fn(&dyn std::any::Any) -> bool>,
}

impl<U: Authenticatable> fmt::Debug for Definition<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Definition").finish_non_exhaustive()
    }
}

impl<U: Authenticatable> ErasedGuard for Definition<U> {
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.check().await })
    }

    fn user_type(&self) -> &'static str {
        std::any::type_name::<U>()
    }

    fn verifies_emails(&self) -> bool {
        self.verified.is_some()
    }

    fn id_column(&self) -> &'static str {
        self.id_column
    }

    fn user_id<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<serde_json::Value>>> {
        Box::pin(async move {
            let id = Auth::<U>::of(request.parts()).await?.id().await?;

            Ok(id.map(serde_json::to_value).transpose()?)
        })
    }

    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.check_password(password).await })
    }

    fn email_verified<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<bool>>> {
        Box::pin(async move {
            let user = Auth::<U>::of(request.parts()).await?.user().await?;

            Ok(user.map(|user| self.verified.is_none_or(|verified| verified(&user))))
        })
    }
}

/// A user that a source other than the session authenticated for this request. The source is
/// either a [`RequestGuard`](super::RequestGuard) that [`Authenticate::via`](super::Authenticate::via)
/// ran, or [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as).
#[derive(Clone)]
pub struct RequestUser<U>(pub(crate) U);

impl<U> fmt::Debug for RequestUser<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("RequestUser").finish_non_exhaustive()
    }
}

/// The [`RequestUser`] without its type, for code that doesn't know the user type, such as
/// [`Throttle`](crate::http::middleware::Throttle) and the `current_password` validation rule.
#[derive(Clone)]
pub(crate) struct ErasedRequestUser {
    pub(crate) user_type: &'static str,
    pub(crate) id: serde_json::Value,
    pub(crate) password: Option<PasswordHash>,
}

impl<U: Authenticatable> RequestUser<U> {
    pub fn insert(extensions: &mut http::Extensions, user: U) {
        if let Ok(id) = serde_json::to_value(user.auth_id()) {
            extensions.insert(ErasedRequestUser {
                user_type: std::any::type_name::<U>(),
                id,
                password: user.auth_password().cloned(),
            });
        }
        extensions.insert(Self(user));
    }
}

/// The request's [`Auth`] values, one for each user type, so that extractors, middleware, and
/// [`Request::user`] share them. Every request gets an `AuthCache` before its middleware run.
#[derive(Debug, Clone, Default)]
pub struct AuthCache(Arc<Mutex<TypeMap>>);

impl AuthCache {
    /// The request's cache, from its extensions or else the active context.
    pub(crate) fn of(extensions: &http::Extensions) -> Option<Self> {
        crate::context::from_request_or_context(extensions, |context| Self::clone(&context.local::<Self>()))
    }

    fn lock(&self) -> MutexGuard<'_, TypeMap> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets the `Auth` for `U`, so the next `Auth` sees the user that a request guard found.
    pub(crate) fn forget<U: Authenticatable>(&self) {
        let removed = self.lock().remove::<Auth<U>>();
        // Drop the `Auth` after the lock, since it can hold the last copy of a loaded user...
        drop(removed);
    }
}

/// The current request's authentication for users of type `U`. Clones share the same state.
///
/// Take `Auth` as a handler or middleware argument on routes in the `web` group:
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::{Authenticatable, UserProvider};
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User { pub name: String }
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # }
/// # use app::User;
/// use laravel::auth::Auth;
///
/// async fn home(auth: Auth<User>) -> laravel::Result<String> {
///     Ok(match auth.user().await? {
///         Some(user) => format!("Hello, {}!", user.name),
///         None => "Hello, guest!".to_owned(),
///     })
/// }
/// ```
///
/// A handler that only logged-in users reach can take [`Authenticated`] instead.
///
/// `Auth` loads the user once per request, from the session or, failing that, from a remember
/// cookie. A session or remember cookie created before the user's password changed doesn't log
/// them in, so changing a password logs the user out on every other device.
///
/// On a route that [`Authenticate::via`](super::Authenticate::via) protects, the user is the one
/// that the route's [`RequestGuard`](super::RequestGuard) authenticated. On such a route, when `U`
/// isn't the session guard's user type, the methods that use the session, such as `login` and
/// `logout`, fail.
pub struct Auth<U: Authenticatable>(Arc<State<U>>);

struct State<U: Authenticatable> {
    session: Option<Stateful<U>>,
    current: Mutex<Current<U>>,
}

/// The session guard's parts. Only an `Auth` for the session guard's user type, on a route with a
/// session, has them.
struct Stateful<U: Authenticatable> {
    provider: Arc<dyn Provider<U>>,
    session: Session,
    encrypter: Encrypter,
    cookies: Option<QueuedCookies>,
    remembered: Option<Remembered<U::Id>>,
}

/// What a request knows about its user. Once the request learns the user's remember token, it
/// keeps the token so that a new remember cookie can reuse it.
struct Current<U> {
    user: Loaded<U>,
    remember_token: Option<String>,
}

/// Whether the request has loaded its user yet. Holding the user in an `Arc` lets `Auth` clone it
/// after releasing the lock.
#[derive(Clone)]
enum Loaded<U> {
    NotYet,
    Guest,
    User(Arc<U>),
}

impl<U> Loaded<U> {
    fn of(user: Option<U>) -> Self {
        user.map_or(Self::Guest, |user| Self::User(Arc::new(user)))
    }
}

/// The session's record of a logged-in user.
#[derive(Serialize, Deserialize)]
struct Stored<Id> {
    id: Id,
    fingerprint: String,
}

/// A remember cookie's value.
#[derive(Serialize, Deserialize)]
struct Remembered<Id> {
    id: Id,
    token: String,
    fingerprint: String,
}

impl<U: Authenticatable> Clone for Auth<U> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<U: Authenticatable> fmt::Debug for Auth<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth").finish_non_exhaustive()
    }
}

impl<U: Authenticatable, S: Send + Sync> FromRequestParts<S> for Auth<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        Self::of(parts).await
    }
}

/// The logged-in user, for handlers that only logged-in users should reach. `Authenticated`
/// dereferences to the user.
///
/// A guest gets the same response that [`Authenticate`](super::Authenticate) gives one. A browser
/// is redirected to the [login page](macro@super::page), and the session remembers the page it
/// asked for so that [`Redirect::intended`](crate::http::Redirect::intended) can return to it. A
/// request that expects JSON, or any request in an application without a login page, gets a `401`.
///
/// The extractor rejects a guest with a [`laravel::Error`](Error) that renders as that response,
/// so your own extractors can build on it with `?`.
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::Authenticatable;
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User { pub name: String }
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # }
/// # use app::User;
/// use laravel::auth::Authenticated;
///
/// async fn dashboard(user: Authenticated<User>) -> String {
///     format!("Hello, {}!", user.name)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Authenticated<U>(pub U);

impl<U> Deref for Authenticated<U> {
    type Target = U;

    fn deref(&self) -> &U {
        &self.0
    }
}

impl<U: Authenticatable, S: Send + Sync> FromRequestParts<S> for Authenticated<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        if let Some(user) = Auth::<U>::of(parts).await?.user().await? {
            return Ok(Self(user));
        }

        Err(super::unauthenticated())
    }
}

impl<U: Authenticatable> Auth<U> {
    /// Returns the request's `Auth`. The first extractor, middleware, or [`Request::user`] call
    /// that needs it creates it.
    pub(crate) async fn of(parts: &Parts) -> Result<Self> {
        let cache = AuthCache::of(&parts.extensions);
        if let Some(auth) = cache.as_ref().and_then(|cache| cache.lock().get::<Self>().cloned()) {
            return Ok(auth);
        }

        let auth = Self::create(parts).await?;
        let Some(cache) = cache else {
            return Ok(auth);
        };

        let mut cached = cache.lock();
        if let Some(existing) = cached.get::<Self>() {
            return Ok(existing.clone());
        }
        cached.insert(auth.clone());

        Ok(auth)
    }

    async fn create(parts: &Parts) -> Result<Self> {
        let Parts {
            extensions, headers, ..
        } = parts;

        let services = super::services(extensions)?;
        let registry = services.resolve::<Registry>().await?;
        let preset = extensions.get::<RequestUser<U>>().map(|user| user.0.clone());

        // A request guard's user needs neither the session guard nor a session...
        let session = match (registry.find::<U>(), extensions.get::<Session>()) {
            (Some(definition), Some(session)) => Some(Stateful {
                encrypter: crate::crypt::of_request(extensions)?,
                provider: (definition.provider)(services).await?,
                session: session.clone(),
                cookies: extensions.get::<QueuedCookies>().cloned(),
                remembered: extensions
                    .get::<EncryptCookies>()
                    .filter(|cookies| cookies.encrypts(COOKIE))
                    .and_then(|_| crate::cookie::parse(headers).find(|cookie| cookie.name() == COOKIE))
                    .and_then(|cookie| serde_json::from_str(cookie.value()).ok()),
            }),
            _ if preset.is_some() => None,
            (None, _) => return Err(super::no_session_guard::<U>()),
            (Some(_), None) => {
                return Err(crate::error::fail(
                    "can't authenticate the user: this route has no request guard and no session; add \
                     `Authenticate::via::<G>()` to the route, or move it to the `web` group",
                ));
            }
        };

        Ok(Self(Arc::new(State {
            session,
            current: Mutex::new(Current {
                user: preset.map_or(Loaded::NotYet, |user| Loaded::User(Arc::new(user))),
                remember_token: None,
            }),
        })))
    }

    /// The logged-in user, or `None` for a guest.
    ///
    /// # Errors
    ///
    /// Fails when the [`UserProvider`](super::UserProvider) fails. Also fails when the session
    /// can't be regenerated after a remember cookie logs the user in, or can't be invalidated after
    /// a password change logs the user out.
    pub async fn user(&self) -> Result<Option<U>> {
        // Clone the user after the lock, since the user type's `Clone` is application code...
        let loaded = self.current().user.clone();
        match loaded {
            Loaded::NotYet => {}
            Loaded::Guest => return Ok(None),
            Loaded::User(user) => return Ok(Some(U::clone(&user))),
        }

        let user = self.load().await?;
        self.set_user(Loaded::of(user.clone()));

        Ok(user)
    }

    /// The logged-in user's ID, or `None` for a guest.
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails.
    pub async fn id(&self) -> Result<Option<U::Id>> {
        Ok(self.user().await?.map(|user| user.auth_id()))
    }

    /// Whether a user is logged in.
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn check(&self) -> Result<bool> {
        Ok(self.user().await?.is_some())
    }

    /// Whether the policy method allows the logged-in user to perform the action, checked the
    /// way [`Authorizable::can`](super::Authorizable::can) checks it. A guest is denied unless the
    /// method takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails or the policy method fails.
    pub async fn can<Args: Send, M>(&self, ability: impl Ability<U, Args, M>, args: Args) -> Result<bool> {
        Ok(ability.check(self.user().await?.as_ref(), args).await?.allowed())
    }

    /// Returns `Ok` when the policy method allows the logged-in user to perform the action, as
    /// [`Authorizable::authorize`](super::Authorizable::authorize) does. A guest gets a `403`
    /// unless the method takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// Returns the denial's HTTP error when the policy denies the action. Also fails when
    /// [`user`](Self::user) fails or the policy method fails.
    pub async fn authorize<Args: Send, M>(&self, ability: impl Ability<U, Args, M>, args: Args) -> Result<()> {
        ability.check(self.user().await?.as_ref(), args).await?.authorize()
    }

    /// Checks a login and password without logging the user in, and returns the matching user.
    /// Returns `None` when the provider doesn't find a user for `login`, the user has no password,
    /// or the password doesn't match.
    ///
    /// A failed check takes the same time whether or not the user exists. When the user's
    /// password hash [needs rehashing](crate::hash::needs_rehash), `validate` stores a new hash
    /// and finds the user again so that the returned user has it.
    ///
    /// Use `validate` when you want to decide what a failed login does yourself. To check the
    /// credentials and log the user in, use [`attempt`](Self::attempt).
    ///
    /// # Errors
    ///
    /// Fails when the provider fails, or when the new hash can't be created or stored. Fails with
    /// a `500` when the request has no session guard for `U`, such as on a route without a session
    /// or a route whose user came from a [`RequestGuard`](super::RequestGuard).
    pub async fn validate(&self, login: &str, password: &Password) -> Result<Option<U>> {
        let provider = &self.stateful("validate")?.provider;
        let user = provider.find_for_login(login).await?;
        let matches = hash::check_login(password.as_str(), user.as_ref().and_then(U::auth_password)).await;
        let Some(user) = user.filter(|_| matches) else {
            return Ok(None);
        };

        if user.auth_password().is_some_and(hash::needs_rehash) && password.as_str().len() <= MAX_PASSWORD_BYTES {
            let rehashed = hash::make(password).await?;
            provider.update_password(&user, &rehashed).await?;

            return provider.find(&user.auth_id()).await;
        }

        Ok(Some(user))
    }

    /// Logs a user in. The session gets a new ID, which prevents session fixation, and stores the
    /// user. Call [`remember`](PendingLogin::remember) to also keep the user logged in with a
    /// cookie.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, user: U) -> laravel::Result<()> {
    /// auth.login(&user).remember(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the session can't be regenerated or a remember token can't be stored. A
    /// remember cookie needs the `EncryptCookies` middleware, which the `web` group includes.
    /// Fails with a `500` when the request has no session guard for `U`, as
    /// [`validate`](Self::validate) does.
    pub fn login<'a>(&'a self, user: &'a U) -> PendingLogin<'a, U> {
        PendingLogin {
            auth: self,
            user,
            remember: false,
        }
    }

    /// Checks a login and password as [`validate`](Self::validate) does, logs the matching user
    /// in, and returns the user. Call [`remember`](PendingAttempt::remember) to also keep the user
    /// logged in with a cookie.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.attempt("taylor@example.com", &password).remember(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When no user matches, fails with a validation error that puts "These credentials do not
    /// match our records." on the user type's [`LOGIN_FIELD`](Authenticatable::LOGIN_FIELD), such
    /// as `email`. A browser is redirected back to the form with the error and its input, and a
    /// JSON client gets a `422`. Also fails when [`validate`](Self::validate) or
    /// [`login`](Self::login) fails.
    pub fn attempt<'a>(&'a self, login: &'a str, password: &'a Password) -> PendingAttempt<'a, U> {
        PendingAttempt {
            auth: self,
            login,
            password,
            remember: false,
        }
    }

    /// Logs the user out. `logout` removes the remember cookie and gives the user a new remember
    /// token, which also invalidates their remember cookies on other devices. It then removes the
    /// session's data and gives the session a new ID and CSRF token.
    ///
    /// # Errors
    ///
    /// Fails when the provider can't store the new remember token, or the session can't be
    /// invalidated. Fails with a `500` when the request has no session guard for `U`, as
    /// [`validate`](Self::validate) does.
    pub async fn logout(&self) -> Result<()> {
        let state = self.stateful("logout")?;

        if let Some(user) = self.user().await? {
            state
                .provider
                .update_remember_token(&user, &try_random(TOKEN_LENGTH)?)
                .await?;
        }

        self.forget_remember_cookie(state);
        state.session.invalidate()?;
        let replaced = std::mem::replace(
            &mut *self.current(),
            Current {
                user: Loaded::Guest,
                remember_token: None,
            },
        );
        // Drop the logged-out user after the lock, since the user type's `Drop` is application code...
        drop(replaced);

        Ok(())
    }

    /// Whether the password matches the logged-in user's password, such as the value of a
    /// "current password" field. Returns `false` for a guest or a user without a password.
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails.
    pub async fn check_password(&self, password: &Password) -> Result<bool> {
        let Some(hash) = self.user().await?.and_then(|user| user.auth_password().cloned()) else {
            return Ok(false);
        };

        Ok(hash::check(password, &hash).await)
    }

    /// Hashes a new password for the logged-in user and stores it through the provider. Sessions
    /// and remember cookies on the user's other devices stop working, and the current session
    /// continues with a new ID. The `database` and `memory` session drivers also delete the
    /// user's other stored sessions. With other drivers, those sessions remain stored until they
    /// expire.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, current: laravel::hash::Password, new: laravel::hash::Password) -> laravel::Result<()> {
    /// if !auth.check_password(&current).await? {
    ///     laravel::validation::invalid!(current_password => "The password is incorrect.");
    /// }
    ///
    /// auth.update_password(&new).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// A guest gets the response that [`Authenticate`](super::Authenticate) gives one. Fails when
    /// the password can't be hashed, such as a password over [`MAX_PASSWORD_BYTES`], or when the
    /// provider fails. Fails with a `500` when the request has no session guard for `U`, as
    /// [`validate`](Self::validate) does.
    pub async fn update_password(&self, password: &Password) -> Result<()> {
        let state = self.stateful("update_password")?;
        let Some(user) = self.user().await? else {
            return Err(super::unauthenticated());
        };
        let hash = hash::make(password).await?;
        state.provider.update_password(&user, &hash).await?;

        let Some(user) = state.provider.find(&user.auth_id()).await? else {
            return self.logout().await;
        };

        self.start_session(state, &user)?;
        state
            .session
            .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
        if let Some(token) = self.remember_token(state, &user) {
            self.queue_remember_cookie(state, &user, token)?;
        }
        self.set_user(Loaded::User(Arc::new(user)));

        Ok(())
    }

    async fn log_in(&self, user: &U, remember: bool) -> Result<()> {
        let state = self.stateful("login")?;
        self.start_session(state, user)?;

        if remember {
            let token = match user.remember_token().filter(|token| !token.is_empty()) {
                Some(token) => token.to_owned(),
                None => {
                    let token = try_random(TOKEN_LENGTH)?;
                    state.provider.update_remember_token(user, &token).await?;
                    token
                }
            };

            self.queue_remember_cookie(state, user, token)?;
        }

        self.set_user(Loaded::User(Arc::new(user.clone())));

        Ok(())
    }

    async fn attempt_login(&self, login: &str, password: &Password, remember: bool) -> Result<U> {
        let Some(user) = self.validate(login, password).await? else {
            return Err(InvalidInput::new().with(U::LOGIN_FIELD, FAILED).into());
        };

        self.log_in(&user, remember).await?;

        Ok(user)
    }

    /// Loads the user from the session or, failing that, from the remember cookie. A session or
    /// cookie with a stale password fingerprint logs nobody in, and `load` removes it.
    async fn load(&self) -> Result<Option<U>> {
        let Some(state) = &self.0.session else {
            return Ok(None);
        };

        if let Some(stored) = state.session.get::<Stored<U::Id>>(SESSION_KEY) {
            let user = state.provider.find(&stored.id).await?;

            if let Some(user) = user.filter(|user| fingerprint_matches(state, user, &stored.fingerprint)) {
                return Ok(Some(user));
            }

            state.session.invalidate()?;
            self.forget_remember_cookie(state);
            return Ok(None);
        }

        let Some(remembered) = &state.remembered else {
            return Ok(None);
        };

        let user = state.provider.find(&remembered.id).await?.filter(|user| {
            user.remember_token()
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(remembered.token.as_bytes())))
                && fingerprint_matches(state, user, &remembered.fingerprint)
        });

        match user {
            Some(user) => {
                self.start_session(state, &user)?;
                self.current().remember_token = Some(remembered.token.clone());
                Ok(Some(user))
            }
            None => {
                self.forget_remember_cookie(state);
                Ok(None)
            }
        }
    }

    fn start_session(&self, state: &Stateful<U>, user: &U) -> Result<()> {
        state.session.regenerate()?;
        state.session.put(
            SESSION_KEY,
            Stored {
                id: user.auth_id(),
                fingerprint: fingerprint(user, state.encrypter.key()),
            },
        );

        Ok(())
    }

    /// The remember token to reuse for a new remember cookie. It is the token that this request
    /// set or logged in with, or else the token in a remember cookie that the browser sent for
    /// this user.
    fn remember_token(&self, state: &Stateful<U>, user: &U) -> Option<String> {
        if let Some(token) = self.current().remember_token.clone() {
            return Some(token);
        }

        state
            .remembered
            .as_ref()
            .filter(|remembered| remembered.id == user.auth_id() && user.remember_token() == Some(&remembered.token))
            .map(|remembered| remembered.token.clone())
    }

    fn queue_remember_cookie(&self, state: &Stateful<U>, user: &U, token: String) -> Result<()> {
        let cookies = state.cookies.as_ref().ok_or_else(|| {
            crate::error::fail("remember cookies need the EncryptCookies middleware, as in the `web` group")
        })?;

        let value = serde_json::to_string(&Remembered {
            id: user.auth_id(),
            token: token.clone(),
            fingerprint: fingerprint(user, state.encrypter.key()),
        })?;
        cookies.queue(Cookie::new(COOKIE, value).forever());
        self.current().remember_token = Some(token);

        Ok(())
    }

    fn forget_remember_cookie(&self, state: &Stateful<U>) {
        if (state.remembered.is_some() || self.current().remember_token.is_some())
            && let Some(cookies) = &state.cookies
        {
            cookies.queue(Removal::from(COOKIE).into());
        }
    }

    /// The session guard's parts, for a method that needs them.
    fn stateful(&self, method: &str) -> Result<&Stateful<U>> {
        self.0.session.as_ref().ok_or_else(|| {
            crate::error::fail(format!(
                "`Auth::{method}` needs a session guard for `{}` and a session, but this request's user came from \
                 a request guard",
                std::any::type_name::<U>()
            ))
        })
    }

    fn current(&self) -> MutexGuard<'_, Current<U>> {
        self.0.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_user(&self, user: Loaded<U>) {
        let replaced = std::mem::replace(&mut self.current().user, user);
        // Drop the replaced user after the lock, since the user type's `Drop` is application code...
        drop(replaced);
    }
}

/// A pending login that [`Auth::login`] returns. Await it to log the user in.
#[must_use = "a login does nothing unless awaited"]
pub struct PendingLogin<'a, U: Authenticatable> {
    auth: &'a Auth<U>,
    user: &'a U,
    remember: bool,
}

impl<U: Authenticatable> fmt::Debug for PendingLogin<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingLogin<'_, U> {
    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days and holds the
    /// user's remember token. `false` is the default.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingLogin<'a, U> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.auth.log_in(self.user, self.remember))
    }
}

/// A pending login attempt that [`Auth::attempt`] returns. Await it to check the credentials and
/// log the user in.
#[must_use = "a login attempt does nothing unless awaited"]
pub struct PendingAttempt<'a, U: Authenticatable> {
    auth: &'a Auth<U>,
    login: &'a str,
    password: &'a Password,
    remember: bool,
}

impl<U: Authenticatable> fmt::Debug for PendingAttempt<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAttempt")
            .field("login", &self.login)
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingAttempt<'_, U> {
    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days and holds the
    /// user's remember token. `false` is the default.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingAttempt<'a, U> {
    type Output = Result<U>;
    type IntoFuture = BoxFuture<'a, Result<U>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.auth.attempt_login(self.login, self.password, self.remember))
    }
}

/// A keyed hash of the user's password hash, which changes whenever the password does.
fn fingerprint<U: Authenticatable>(user: &U, key: &[u8]) -> String {
    hmac::sign(key, [password_hash(user)])
}

fn fingerprint_matches<U: Authenticatable>(state: &Stateful<U>, user: &U, fingerprint: &str) -> bool {
    super::signed(&state.encrypter, password_hash(user), fingerprint)
}

fn password_hash<U: Authenticatable>(user: &U) -> &[u8] {
    user.auth_password().map_or("", |hash| hash.as_str()).as_bytes()
}

/// Converts an [`Authenticated`] user into mail recipients through the user type's own
/// conversion, so that a handler can write `mail::to(&user)`.
impl<'a, U> crate::mail::address::Recipients for &'a Authenticated<U>
where
    &'a U: Into<crate::mail::address::Address>,
{
    fn into_addresses(self) -> Vec<crate::mail::address::Address> {
        vec![(&self.0).into()]
    }
}

/// Converts an [`Authenticated`] user into notifiables through the inner user, so that a handler
/// can write `notification::to(&user)`.
impl<'a, N> crate::notification::Notifiables<'a, N> for &'a Authenticated<N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        vec![&self.0]
    }
}
