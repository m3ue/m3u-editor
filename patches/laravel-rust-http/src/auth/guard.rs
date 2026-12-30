mod two_factor;

pub use two_factor::{PendingTwoFactor, TwoFactor, TwoFactorRequired, pending_two_factor_code};

use std::fmt;
use std::net::IpAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use futures_util::future::BoxFuture;
use http::request::Parts;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::events::{
    AttemptingLogin, CredentialsValidated, CurrentDeviceLoggedOut, LoggedIn, LoggedOut, LoginFailed, LoginThrottled,
    OtherDevicesLoggedOut, PasswordUpdated, UserAuthenticated,
};
use super::{Ability, Authenticatable, ErasedGuard, Provider, Registry, ResolveProvider, SESSION_KEY, Scopes};
#[cfg(feature = "database")]
use super::{PersonalAccessToken, tokens};
use crate::container::Services;
use crate::context::Internals;
use crate::cookie::{Cookie, EncryptCookies, QueuedCookies, Removal};
use crate::crypt::{Encrypter, hmac};
use crate::error::{Error, Result};
use crate::event::emit;
use crate::hash::{self, MAX_PASSWORD_BYTES, Password, PasswordHash};
use crate::http::Request;
use crate::http::request::{client_ip, ip_network};
use crate::lang;
use crate::rate_limit::{self, Limit, LimitInternals as _, TooManyAttemptsInternals as _};
use crate::session::{Session, SessionInternals as _};
use crate::str::{Str as _, try_random};
use crate::type_map::TypeMap;
use crate::validation::InvalidInput;

/// The length of the remember tokens that guards generate.
const TOKEN_LENGTH: usize = 60;
const LOGIN_LIMIT: Limit = Limit::per_minute(5);

/// The message a failed [`Auth::attempt`] gives the user type's login field.
const FAILED: &str = "These credentials do not match our records.";

/// The session guard's remember cookie.
pub(super) const COOKIE: &str = "remember_web";

/// How long a remember cookie lasts by default: 400 days, the longest that browsers allow.
pub(super) const DEFAULT_REMEMBER_LIFETIME: Duration = Duration::from_secs(400 * 24 * 60 * 60);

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

    fn scopes<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<Scopes>>> {
        Box::pin(async move { Auth::<U>::of(request.parts()).await?.scopes().await })
    }

    fn user_type(&self) -> &'static str {
        std::any::type_name::<U>()
    }

    fn verifies_emails(&self) -> bool {
        self.verified.is_some()
    }

    fn supports_two_factor(&self) -> bool {
        U::TWO_FACTOR_FIELD.is_some()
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
pub struct RequestUser<U> {
    pub(crate) user: U,
    pub(crate) acting_as: bool,
}

impl<U> fmt::Debug for RequestUser<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("RequestUser").finish_non_exhaustive()
    }
}

/// Marks that an optional [`RequestGuard`](super::RequestGuard) ran for `U` without session
/// fallback and found no user, so [`Auth<U>`] resolves as a guest instead of reading the session
/// or failing for lack of one.
#[derive(Clone)]
struct GuestUser<U>(std::marker::PhantomData<fn() -> U>);

/// The [`RequestUser`] without its type, for code that doesn't know the user type, such as
/// [`Throttle`](crate::http::middleware::Throttle) and the `current_password` validation rule.
#[derive(Clone)]
pub(crate) struct ErasedRequestUser {
    pub(crate) user_type: &'static str,
    pub(crate) id: serde_json::Value,
    pub(crate) password: Option<PasswordHash>,
    pub(crate) acting_as: bool,
}

/// The [`GuestUser`] without its type, so stateless validation rules can tell a route protected by
/// an optional [`RequestGuard`](super::RequestGuard) from one with no guard at all.
#[derive(Clone, Copy)]
pub(crate) struct ErasedGuestUser {
    pub(crate) user_type: &'static str,
}

impl<U: Authenticatable> RequestUser<U> {
    pub fn insert(extensions: &mut http::Extensions, user: U) {
        Self::store(extensions, user, false);
    }

    /// Stores a user that request guards leave in place, for
    /// [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as).
    pub fn acting_as(extensions: &mut http::Extensions, user: U) {
        Self::store(extensions, user, true);
    }

    /// Clears a request guard's user or guest mark for `U`, returning whether either was present.
    pub(crate) fn clear(extensions: &mut http::Extensions) -> bool {
        let removed_user = extensions.remove::<Self>().is_some();
        if removed_user
            && extensions
                .get::<ErasedRequestUser>()
                .is_some_and(|user| user.user_type == std::any::type_name::<U>())
        {
            extensions.remove::<ErasedRequestUser>();
        }

        let removed_guest = Self::clear_guest(extensions);

        removed_user || removed_guest
    }

    /// Marks `U` as a guest from an optional request guard, replacing any earlier request-guard
    /// user for `U`.
    pub(crate) fn mark_guest(extensions: &mut http::Extensions) {
        Self::clear(extensions);
        extensions.insert(GuestUser::<U>(std::marker::PhantomData));
        extensions.insert(ErasedGuestUser {
            user_type: std::any::type_name::<U>(),
        });
    }

    fn clear_guest(extensions: &mut http::Extensions) -> bool {
        let removed = extensions.remove::<GuestUser<U>>().is_some();
        if removed
            && extensions
                .get::<ErasedGuestUser>()
                .is_some_and(|guest| guest.user_type == std::any::type_name::<U>())
        {
            extensions.remove::<ErasedGuestUser>();
        }
        removed
    }

    fn store(extensions: &mut http::Extensions, user: U, acting_as: bool) {
        Self::clear_guest(extensions);
        if let Ok(id) = serde_json::to_value(user.auth_id()) {
            extensions.insert(ErasedRequestUser {
                user_type: std::any::type_name::<U>(),
                id,
                password: user.auth_password().cloned(),
                acting_as,
            });
        }
        extensions.insert(Self { user, acting_as });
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

/// Whether the current request's token allows `scope` for `user`.
///
/// Checks the loaded `Auth<U>` in the active request's [`AuthCache`]. When `user` is authenticated
/// by a personal access token, a [`RequestGuard`](super::RequestGuard) that added [`Scopes`], or
/// `acting_as(..).with_scopes(..)` in a test, returns whether those scopes allow `scope`. For
/// browser sessions, other users, or calls outside a request, returns `true`.
#[must_use]
pub(crate) fn user_token_can<U: Authenticatable>(user: &U, scope: &str) -> bool {
    let Some(context) = crate::context::Context::current() else {
        return true;
    };
    let auth = {
        let cache = context.local::<AuthCache>();
        let guard = cache.lock();
        guard.get::<Auth<U>>().cloned()
    };
    let Some(auth) = auth else {
        return true;
    };
    let loaded = auth.current().user.clone();
    match loaded {
        #[cfg(feature = "database")]
        Loaded::Token(loaded_user, token) if loaded_user.auth_id() == user.auth_id() => token.scopes.allows(scope),
        Loaded::Limited(loaded_user, scopes) if loaded_user.auth_id() == user.auth_id() => scopes.allows(scope),
        _ => true,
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
/// `Auth` loads the user once per request. On `web` routes it checks the session, then the remember
/// cookie. On `api` routes, and on routes with neither a group nor a session, it accepts a bearer
/// token when you enable personal access tokens. Changing a password invalidates other sessions and
/// remember cookies, but leaves tokens valid.
///
/// On a route that [`Authenticate::via`](super::Authenticate::via) protects, the user is the one
/// that the route's [`RequestGuard`](super::RequestGuard) authenticated. On such a route, when `U`
/// isn't the session guard's user type, the methods that use the session, such as `login` and
/// `logout`, fail.
#[derive(Clone)]
pub struct Auth<U: Authenticatable>(Arc<State<U>>);

struct State<U: Authenticatable> {
    guard: Guard<U>,
    ip: IpAddr,
    current: Mutex<Current<U>>,
}

/// How an `Auth` resolves its user and session operations.
enum Guard<U: Authenticatable> {
    /// A route with a session and a session guard for `U`.
    Session(Stateful<U>),
    #[cfg(feature = "database")]
    Bearer(LazyProvider<U>, Option<tokens::Bearer>),
    /// A route with a request guard or `acting_as`, plus the session guard's provider when `U` is
    /// the session guard's user type.
    Request(Option<LazyProvider<U>>),
    /// A route with neither a session nor a request guard, carrying the session guard's provider so
    /// [`Auth::validate`] works while reading the user and session methods fail.
    Stateless(LazyProvider<U>),
}

/// Resolves the session guard's user provider on demand so stateless routes don't look it up
/// unless [`Auth::validate`] runs.
struct LazyProvider<U: Authenticatable> {
    services: Services,
    resolve: ResolveProvider<U>,
}

impl<U: Authenticatable> LazyProvider<U> {
    async fn resolve(&self) -> Result<Arc<dyn Provider<U>>> {
        (self.resolve)(self.services.clone()).await
    }
}

/// The session guard's parts. Only an `Auth` for the session guard's user type, on a route with a
/// session, has them.
struct Stateful<U: Authenticatable> {
    provider: Arc<dyn Provider<U>>,
    session: Session,
    encrypter: Encrypter,
    cookies: Option<QueuedCookies>,
    remembered: Option<Remembered<U::Id>>,
    remember_for: Duration,
}

/// What a request knows about its user. Once the request learns the user's remember token, it
/// keeps the token so that a new remember cookie can reuse it.
struct Current<U> {
    user: Loaded<U>,
    remember_token: Option<String>,
    via_remember: bool,
}

/// Whether the request has loaded its user yet. Holding the user in an `Arc` lets `Auth` clone it
/// after releasing the lock.
#[derive(Clone)]
enum Loaded<U> {
    NotYet,
    Guest,
    User(Arc<U>),
    #[cfg(feature = "database")]
    Token(Arc<U>, Arc<PersonalAccessToken>),
    Limited(Arc<U>, Arc<Scopes>),
}

/// Whether a login and password are valid. An invalid check holds the user that the login belongs
/// to, if any.
enum Checked<U> {
    Valid(U),
    Invalid(Option<U>),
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
    expires: u64,
}

impl<Id> Remembered<Id> {
    fn is_expired(&self) -> bool {
        self.expires <= now()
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
/// Extract `Option<Authenticated<U>>` instead to get `None` for a guest.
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

        Err(super::middleware::reject_guest(parts))
    }
}

impl<U: Authenticatable, S: Send + Sync> OptionalFromRequestParts<S> for Authenticated<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Option<Self>> {
        Ok(Auth::<U>::of(parts).await?.user().await?.map(Self))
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
        let extensions = &parts.extensions;
        let services = super::services(extensions)?;
        let registry = services.resolve::<Registry>().await?;
        let preset = extensions.get::<RequestUser<U>>().map(|user| user.user.clone());
        let guest = preset.is_none() && extensions.get::<GuestUser<U>>().is_some();

        let definition = registry.find::<U>();
        let lazy_provider = |definition: Arc<Definition<U>>| LazyProvider {
            services: services.clone(),
            resolve: definition.provider,
        };

        // A request guard's user needs neither the session guard nor a session...
        // An optional request guard without `.or_session()` stays a guest instead of reading the session...
        let guard = match (definition, extensions.get::<Session>()) {
            (definition, _) if guest => Guard::Request(definition.map(lazy_provider)),
            (Some(definition), Some(session)) => Guard::Session(Stateful {
                encrypter: crate::crypt::of_request(extensions)?,
                provider: (definition.provider)(services).await?,
                session: session.clone(),
                cookies: extensions.get::<QueuedCookies>().cloned(),
                remembered: Self::read_remember_cookie(parts),
                remember_for: registry.remember_for,
            }),
            (definition, _) if preset.is_some() => Guard::Request(definition.map(lazy_provider)),
            (None, _) => return Err(super::no_session_guard::<U>()),
            #[cfg(feature = "database")]
            (Some(definition), None) if registry.accepts_tokens(extensions) => {
                let bearer = crate::http::request::bearer_token(&parts.headers).and_then(tokens::Bearer::parse);
                Guard::Bearer(lazy_provider(definition), bearer)
            }
            (Some(definition), None) if extensions.get::<super::middleware::StatefulGuest>().is_some() => {
                Guard::Request(Some(lazy_provider(definition)))
            }
            (Some(definition), None) => Guard::Stateless(lazy_provider(definition)),
        };

        let user = match preset {
            Some(user) if let Some(scopes) = extensions.get::<Scopes>() => {
                Loaded::Limited(Arc::new(user), Arc::new(scopes.clone()))
            }
            Some(user) => Loaded::User(Arc::new(user)),
            None if guest => Loaded::Guest,
            None => Loaded::NotYet,
        };

        Ok(Self(Arc::new(State {
            guard,
            ip: client_ip(extensions),
            current: Mutex::new(Current {
                user,
                remember_token: None,
                via_remember: false,
            }),
        })))
    }

    /// The logged-in user, or `None` for a guest.
    ///
    /// # Errors
    ///
    /// Fails when the route has no guard, the token store or [`UserProvider`](super::UserProvider)
    /// fails, or the session can't be regenerated or invalidated.
    pub async fn user(&self) -> Result<Option<U>> {
        // Clone the user after the lock, since the user type's `Clone` is application code...
        let loaded = self.current().user.clone();
        match loaded {
            Loaded::NotYet => {}
            Loaded::Guest => return Ok(None),
            Loaded::User(user) | Loaded::Limited(user, _) => return Ok(Some(U::clone(&user))),
            #[cfg(feature = "database")]
            Loaded::Token(user, _) => return Ok(Some(U::clone(&user))),
        }

        let user = self.load().await?;
        if user.is_none() {
            self.set_user(Loaded::Guest);
        }

        Ok(user)
    }

    /// The personal access token that authenticated this request. Returns `None` for a guest,
    /// a session, or a user set by a request guard or test.
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails.
    #[cfg(feature = "database")]
    pub async fn token(&self) -> Result<Option<PersonalAccessToken>> {
        self.user().await?;
        Ok(match &self.current().user {
            Loaded::Token(_, token) => Some((**token).clone()),
            _ => None,
        })
    }

    /// Whether the token allows this scope. A session allows every scope and a guest has none.
    /// Check the user's policy separately with [`can`](Self::can).
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails.
    pub async fn token_can(&self, scope: impl AsRef<str>) -> Result<bool> {
        Ok(self.scopes().await?.is_some_and(|scopes| scopes.allows(scope.as_ref())))
    }

    async fn scopes(&self) -> Result<Option<Scopes>> {
        self.user().await?;
        Ok(match &self.current().user {
            #[cfg(feature = "database")]
            Loaded::Token(_, token) => Some(token.scopes.clone()),
            Loaded::Limited(_, scopes) => Some((**scopes).clone()),
            Loaded::User(_) => Some(Scopes::All),
            Loaded::Guest | Loaded::NotYet => None,
        })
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

    /// Whether the current request authenticated the user from a remember cookie rather than an
    /// existing session or a login during this request.
    ///
    /// Returns `false` for a guest, for a user loaded from the session (even if the browser also
    /// sent a remember cookie), after [`login`](Self::login) or [`logout`](Self::logout) runs on
    /// the same request, and for a user authenticated by a [`RequestGuard`](super::RequestGuard)
    /// or [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as).
    ///
    /// # Errors
    ///
    /// Fails as [`user`](Self::user) does.
    pub async fn via_remember(&self) -> Result<bool> {
        self.user().await?;

        Ok(self.current().via_remember)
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

    /// Returns the user whose login and password match, or `None` if the credentials are invalid.
    ///
    /// `validate` doesn't log the user in or start a two-factor challenge. To require a code
    /// for enrolled users, use [`attempt`](Self::attempt) or call [`with_two_factor`](PendingLogin::with_two_factor)
    /// on the login after checking the credentials yourself.
    ///
    /// A failed check takes the same time whether or not the user exists. When the user's
    /// password hash [needs rehashing](crate::hash::needs_rehash), `validate` stores a new hash
    /// and finds the user again so that the returned user has it.
    ///
    /// # Errors
    ///
    /// Fails when the login limit is reached, the cache or provider fails, or the new hash
    /// can't be created or stored. Fails with a `500` when no session guard is registered for `U`.
    pub async fn validate(&self, login: &str, password: &Password) -> Result<Option<U>> {
        let provider = self.provider().await?;
        let key = self.limit_login(login, LOGIN_LIMIT).await?;

        Ok(match Self::check_credentials(&*provider, login, password).await? {
            Checked::Valid(user) => {
                rate_limit::clear(&key).await?;
                Some(user)
            }
            Checked::Invalid(_) => None,
        })
    }

    /// Logs the given user in without checking a password or asking for a second factor.
    /// The session gets a new ID to prevent session fixation. Call [`remember`](PendingLogin::remember)
    /// to keep the user logged in with a cookie or [`with_two_factor`](PendingLogin::with_two_factor)
    /// to ask enrolled users for a code first.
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
    /// Fails with a `500` when the request has no session guard for `U` or no session, such as on
    /// a route in the `api` group or one whose user came from a
    /// [`RequestGuard`](super::RequestGuard).
    pub fn login<'a>(&'a self, user: &'a U) -> PendingLogin<'a, U> {
        PendingLogin {
            auth: self,
            user,
            action: LoginAction::SignIn,
            remember: false,
        }
    }

    /// Checks a login and password, logs the matching user in, and returns the user. Call
    /// [`remember`](PendingAttempt::remember) to keep the user logged in with a cookie or
    /// [`throttle`](PendingAttempt::throttle) to change the limit of five attempts per minute.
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
    /// JSON client gets a `422`. A throttled attempt reports the wait on the same field with a `429`.
    ///
    /// Returns [`TwoFactorRequired`] for an enrolled user. Propagate it with `?` to show the
    /// challenge page. The user remains a guest until they complete the challenge.
    /// Also fails when the provider, session, or rate limiter fails.
    pub fn attempt<'a>(&'a self, login: &'a str, password: &'a Password) -> PendingAttempt<'a, U> {
        PendingAttempt {
            auth: self,
            login,
            password,
            remember: false,
            limit: LOGIN_LIMIT,
        }
    }

    /// Logs the user out. `logout` removes the remember cookie and gives the user a new remember
    /// token, which also invalidates their remember cookies on other devices. It then removes the
    /// session's data and gives the session a new ID and CSRF token.
    ///
    /// To keep the user logged in on their other devices, use
    /// [`logout_current_device`](Self::logout_current_device).
    ///
    /// # Errors
    ///
    /// Fails when the provider can't store the new remember token, or the session can't be
    /// invalidated. Fails with a `500` when the request has no session guard for `U` or no
    /// session, as [`login`](Self::login) does.
    pub async fn logout(&self) -> Result<()> {
        let state = self.stateful("logout")?;
        let user = self.user().await?;

        if let Some(user) = &user {
            state
                .provider
                .update_remember_token(user, &two_factor::rotate_token(user)?)
                .await?;
        }

        self.clear_session(state)?;
        if let Some(user) = user {
            emit(LoggedOut { user }).await;
        }

        Ok(())
    }

    /// Logs the user out of the current device only. Like [`logout`](Self::logout), it removes the
    /// remember cookie and the session's data and gives the session a new ID and CSRF token, but
    /// it keeps the user's remember token, so their remember cookies on other devices keep working.
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails or the session can't be invalidated. Fails with a
    /// `500` when the request has no session guard for `U` or no session, as
    /// [`login`](Self::login) does.
    pub async fn logout_current_device(&self) -> Result<()> {
        let state = self.stateful("logout_current_device")?;
        let user = self.user().await?;

        self.clear_session(state)?;
        if let Some(user) = user {
            emit(CurrentDeviceLoggedOut { user }).await;
        }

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

    /// Confirms the current password for routes protected by [`RequirePassword`](super::RequirePassword).
    ///
    /// # Errors
    ///
    /// Fails for a guest, a missing session, or a provider error. An incorrect password
    /// returns a validation error on `password`.
    pub async fn confirm_password(&self, password: &Password) -> Result<()> {
        let state = self.stateful("confirm_password")?;
        self.verify_password(password).await?;
        state
            .session
            .put(super::PASSWORD_CONFIRMED_AT, crate::clock::system_now());
        Ok(())
    }

    /// Checks the current password and signs the user out of their other browser sessions.
    /// Personal access tokens stay valid.
    ///
    /// # Errors
    ///
    /// Fails as [`confirm_password`](Self::confirm_password) does, or if the password can't be rehashed.
    pub async fn logout_other_devices(&self, password: &Password) -> Result<()> {
        self.stateful("logout_other_devices")?;
        self.verify_password(password).await?;
        self.replace_password(password).await?;
        Ok(())
    }

    async fn verify_password(&self, password: &Password) -> Result<()> {
        if !self.check().await? {
            return Err(super::unauthenticated());
        }
        if !self.check_password(password).await? {
            return Err(InvalidInput::new()
                .with("password", lang::get!("The provided password is incorrect."))
                .into());
        }
        Ok(())
    }

    /// Hashes a new password for the logged-in user and stores it through the provider. Sessions
    /// and remember cookies on the user's other devices stop working. Personal access tokens stay
    /// valid. When the user has a session, it continues with a new ID, and the `database` and
    /// `memory` session drivers also delete the user's other stored sessions.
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
    /// provider fails. Requires a session or a personal access token.
    pub async fn update_password(&self, password: &Password) -> Result<()> {
        if let Some(user) = self.replace_password(password).await? {
            emit(PasswordUpdated { user }).await;
        }
        Ok(())
    }

    async fn replace_password(&self, password: &Password) -> Result<Option<U>> {
        let provider = match &self.0.guard {
            #[cfg(feature = "database")]
            Guard::Bearer(provider, _) => provider.resolve().await?,
            _ => Arc::clone(&self.stateful("update_password")?.provider),
        };
        let Some(user) = self.user().await? else {
            return Err(super::unauthenticated());
        };
        let hash = hash::make(password).await?;
        provider.update_password(&user, &hash).await?;

        let Some(user) = provider.find(&user.auth_id()).await? else {
            if matches!(self.0.guard, Guard::Session(_)) {
                self.logout().await?;
            }
            self.set_user(Loaded::Guest);
            return Ok(None);
        };

        if let Guard::Session(state) = &self.0.guard {
            self.start_session(state, &user)?;
            state
                .session
                .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
            if let Some(token) = self.remember_token(state, &user) {
                self.queue_remember_cookie(state, &user, token)?;
            }
        }
        let updated = Arc::new(user.clone());
        let loaded = match &self.current().user {
            #[cfg(feature = "database")]
            Loaded::Token(_, token) => Loaded::Token(updated, Arc::clone(token)),
            Loaded::Limited(_, scopes) => Loaded::Limited(updated, Arc::clone(scopes)),
            _ => Loaded::User(updated),
        };
        self.set_user(loaded);
        emit(OtherDevicesLoggedOut { user: user.clone() }).await;

        Ok(Some(user))
    }

    async fn complete_login(&self, state: &Stateful<U>, user: &U, remember: bool) -> Result<()> {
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
        self.current().via_remember = false;
        emit(LoggedIn {
            user: user.clone(),
            remember,
        })
        .await;
        emit(UserAuthenticated { user: user.clone() }).await;

        Ok(())
    }

    async fn limit_login(&self, login: &str, limit: Limit) -> Result<String> {
        let ip = self.0.ip;
        let key = format!(
            "login:{}:{}:{}|{}",
            limit.max(),
            limit.millis(),
            login.trim().ascii().to_lowercase(),
            ip_network(ip)
        );

        if let Err(error) = rate_limit::attempt(&key, limit).await? {
            emit(LoginThrottled {
                login: login.to_owned(),
                ip,
                retry_after: error.retry_after(),
            })
            .await;

            let seconds = error.retry_after_seconds();
            let message = lang::choice!(
                seconds,
                "Too many login attempts. Please try again in :seconds second.",
                "Too many login attempts. Please try again in :seconds seconds.",
                seconds = seconds,
            );

            return Err(Error::new(429, InvalidInput::new().with(U::LOGIN_FIELD, message)));
        }

        Ok(key)
    }

    /// Checks a login and password for [`validate`](Self::validate) and [`attempt`](Self::attempt),
    /// rehashing the password of a valid user when it needs it.
    async fn check_credentials(provider: &dyn Provider<U>, login: &str, password: &Password) -> Result<Checked<U>> {
        let user = provider.find_for_login(login).await?;
        let matches = hash::check_login(password.as_str(), user.as_ref().and_then(U::auth_password)).await;
        let mut user = match user {
            Some(user) if matches => user,
            user => return Ok(Checked::Invalid(user)),
        };

        if user.auth_password().is_some_and(hash::needs_rehash) && password.as_str().len() <= MAX_PASSWORD_BYTES {
            let rehashed = hash::make(password).await?;
            provider.update_password(&user, &rehashed).await?;

            let Some(rehashed) = provider.find(&user.auth_id()).await? else {
                return Ok(Checked::Invalid(None));
            };
            user = rehashed;
        }

        emit(CredentialsValidated { user: user.clone() }).await;

        Ok(Checked::Valid(user))
    }

    fn clear_session(&self, state: &Stateful<U>) -> Result<()> {
        self.forget_remember_cookie(state);
        state.session.invalidate()?;
        let replaced = std::mem::replace(
            &mut *self.current(),
            Current {
                user: Loaded::Guest,
                remember_token: None,
                via_remember: false,
            },
        );
        // Drop the logged-out user after the lock, since the user type's `Drop` is application code...
        drop(replaced);

        Ok(())
    }

    /// Loads the user from the session or, failing that, from the remember cookie, and keeps a
    /// user it finds. A session or cookie with a stale password fingerprint logs nobody in, and
    /// `load` removes it.
    async fn load(&self) -> Result<Option<U>> {
        let state = match &self.0.guard {
            Guard::Session(state) => state,
            Guard::Request(_) => return Ok(None),
            #[cfg(feature = "database")]
            Guard::Bearer(_, None) => return Ok(None),
            #[cfg(feature = "database")]
            Guard::Bearer(provider, Some(bearer)) => {
                let provider = provider.resolve().await?;
                let Some((user, token)) = tokens::authenticate(&*provider, bearer).await? else {
                    return Ok(None);
                };
                self.set_user(Loaded::Token(Arc::new(user.clone()), Arc::new(token)));
                emit(UserAuthenticated { user: user.clone() }).await;
                return Ok(Some(user));
            }
            Guard::Stateless(_) => {
                return Err(crate::error::fail(
                    "can't authenticate the user: this route has no request guard and no session; add \
                     `Authenticate::via::<G>()` to the route, turn on personal access tokens with \
                     `auth.tokens()`, or move the route to the `web` group",
                ));
            }
        };

        if let Some(stored) = state.session.get::<Stored<U::Id>>(SESSION_KEY) {
            let user = match state.provider.find(&stored.id).await? {
                Some(user) if fingerprint_matches(state, &user, &stored.fingerprint) => user,
                stale => {
                    state.session.invalidate()?;
                    self.forget_remember_cookie(state);
                    if let Some(user) = stale {
                        emit(CurrentDeviceLoggedOut { user }).await;
                    }

                    return Ok(None);
                }
            };

            self.set_user(Loaded::User(Arc::new(user.clone())));
            emit(UserAuthenticated { user: user.clone() }).await;

            return Ok(Some(user));
        }

        let Some(remembered) = &state.remembered else {
            return Ok(None);
        };

        if remembered.is_expired() {
            self.forget_remember_cookie(state);
            return Ok(None);
        }

        let Some(user) = state.provider.find(&remembered.id).await?.filter(|user| {
            user.remember_token()
                .is_some_and(|token| bool::from(token.as_bytes().ct_eq(remembered.token.as_bytes())))
                && fingerprint_matches(state, user, &remembered.fingerprint)
        }) else {
            self.forget_remember_cookie(state);
            return Ok(None);
        };

        self.start_session(state, &user)?;
        {
            let mut current = self.current();
            current.remember_token = Some(remembered.token.clone());
            current.via_remember = true;
        }
        self.set_user(Loaded::User(Arc::new(user.clone())));
        emit(LoggedIn {
            user: user.clone(),
            remember: true,
        })
        .await;

        Ok(Some(user))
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

    fn read_remember_cookie(parts: &Parts) -> Option<Remembered<U::Id>> {
        if !parts.extensions.get::<EncryptCookies>()?.encrypts(COOKIE) {
            return None;
        }

        let cookie = crate::cookie::parse(&parts.headers).find(|cookie| cookie.name() == COOKIE)?;
        match serde_json::from_str(cookie.value()) {
            Ok(remembered) => Some(remembered),
            Err(_) => {
                parts
                    .extensions
                    .get::<QueuedCookies>()?
                    .queue(Removal::from(COOKIE).into());
                None
            }
        }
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
            .filter(|remembered| {
                !remembered.is_expired()
                    && remembered.id == user.auth_id()
                    && user.remember_token() == Some(&remembered.token)
            })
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
            expires: now().saturating_add(state.remember_for.as_secs()),
        })?;
        cookies.queue(Cookie::new(COOKIE, value).max_age(state.remember_for));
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

    /// The session guard's provider, resolved on demand for stateless routes.
    pub(super) async fn provider(&self) -> Result<Arc<dyn Provider<U>>> {
        match &self.0.guard {
            Guard::Session(state) => Ok(Arc::clone(&state.provider)),
            #[cfg(feature = "database")]
            Guard::Bearer(provider, _) => provider.resolve().await,
            Guard::Request(Some(provider)) | Guard::Stateless(provider) => provider.resolve().await,
            Guard::Request(None) => Err(super::no_session_guard::<U>()),
        }
    }

    /// The session guard's parts, for a method that needs them.
    fn stateful(&self, method: &str) -> Result<&Stateful<U>> {
        match &self.0.guard {
            Guard::Session(state) => Ok(state),
            #[cfg(feature = "database")]
            Guard::Bearer(_, _) => Err(crate::error::fail(format!(
                "`Auth::{method}` needs a session. To log out an API client, revoke the token instead."
            ))),
            Guard::Request(_) => Err(crate::error::fail(format!(
                "`Auth::{method}` needs a session guard for `{}` and a session, but this request uses a request guard \
                 instead of the session guard",
                std::any::type_name::<U>()
            ))),
            Guard::Stateless(_) => Err(crate::error::fail(format!(
                "`Auth::{method}` needs a session, but this route has none; move it to the `web` group",
            ))),
        }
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
    action: LoginAction,
    remember: bool,
}

#[derive(Debug)]
enum LoginAction {
    SignIn,
    Challenge,
}

impl<U: Authenticatable> fmt::Debug for PendingLogin<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("action", &self.action)
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingLogin<'_, U> {
    /// Asks users who have enabled two-factor authentication for a code before signing them in.
    /// Other users sign in immediately. [`Auth::attempt`] does this automatically.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// # async fn callback<U: Authenticatable>(auth: Auth<U>, user: U) -> laravel::Result<()> {
    /// auth.login(&user).with_two_factor().remember(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting the login returns [`TwoFactorRequired`] for an enrolled user. Propagate it
    /// with `?` to show the challenge page. Other errors are the same as for [`Auth::login`].
    pub fn with_two_factor(mut self) -> Self {
        if self.user.two_factor().is_some() {
            self.action = LoginAction::Challenge;
        }
        self
    }

    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days, or as long as
    /// [`AuthConfig::remember_for`](super::AuthConfig::remember_for) sets, and holds the user's
    /// remember token. `false` is the default.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }

    async fn run(self) -> Result<()> {
        let state = self.auth.stateful("login")?;
        state.session.forget(super::PASSWORD_CONFIRMED_AT);
        state.session.forget(two_factor::SETUP);
        state.session.forget(two_factor::CHALLENGE);

        match self.action {
            LoginAction::SignIn => self.auth.complete_login(state, self.user, self.remember).await,
            LoginAction::Challenge => self.auth.begin_challenge(state, self.user, self.remember).await,
        }
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingLogin<'a, U> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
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
    limit: Limit,
}

impl<U: Authenticatable> fmt::Debug for PendingAttempt<'_, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAttempt")
            .field("login", &self.login)
            .field("remember", &self.remember)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<U: Authenticatable> PendingAttempt<'_, U> {
    /// Sets whether to also remember the user with a cookie, so they stay logged in after the
    /// session ends. With `true`, the encrypted `remember_web` cookie lasts 400 days, or as long as
    /// [`AuthConfig::remember_for`](super::AuthConfig::remember_for) sets, and holds the user's
    /// remember token. `false` is the default.
    pub fn remember(mut self, remember: bool) -> Self {
        self.remember = remember;
        self
    }

    /// Overrides the default of five attempts per minute for this login and [client network](Request::ip_network).
    ///
    /// The limit ignores case, accents, and surrounding whitespace. The user provider still
    /// receives the original login. Laravel counts each attempt before checking the password and
    /// clears the count when the password matches. Different limits count attempts separately.
    ///
    /// ```no_run
    /// # use laravel::auth::{Auth, Authenticatable};
    /// use laravel::rate_limit::Limit;
    ///
    /// # async fn example<U: Authenticatable>(auth: Auth<U>, password: laravel::hash::Password) -> laravel::Result<()> {
    /// auth.attempt("taylor@example.com", &password)
    ///     .throttle(Limit::per_minute(3))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// When the limit is reached, awaiting the attempt returns a validation error on the user's
    /// [`LOGIN_FIELD`](Authenticatable::LOGIN_FIELD) with the number of seconds to wait. Cache
    /// errors propagate to the caller, including errors clearing the count after login.
    pub fn throttle(mut self, limit: Limit) -> Self {
        self.limit = limit;
        self
    }

    async fn run(self) -> Result<U> {
        let state = self.auth.stateful("attempt")?;
        let key = self.auth.limit_login(self.login, self.limit).await?;
        emit(AttemptingLogin {
            login: self.login.to_owned(),
            remember: self.remember,
        })
        .await;

        let user = match Auth::check_credentials(&*state.provider, self.login, self.password).await? {
            Checked::Valid(user) => user,
            Checked::Invalid(user) => {
                emit(LoginFailed {
                    user,
                    login: self.login.to_owned(),
                })
                .await;

                return Err(InvalidInput::new().with(U::LOGIN_FIELD, lang::get!(FAILED)).into());
            }
        };

        rate_limit::clear(&key).await?;
        self.auth
            .login(&user)
            .with_two_factor()
            .remember(self.remember)
            .run()
            .await?;

        Ok(user)
    }
}

impl<'a, U: Authenticatable> IntoFuture for PendingAttempt<'a, U> {
    type Output = Result<U>;
    type IntoFuture = BoxFuture<'a, Result<U>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// The second factor's identity stays the same when the user consumes or replaces codes.
fn fingerprint<U: Authenticatable>(user: &U, key: &[u8]) -> String {
    hmac::sign(key, [password_hash(user), two_factor::identity(user)])
}

fn fingerprint_matches<U: Authenticatable>(state: &Stateful<U>, user: &U, fingerprint: &str) -> bool {
    let parts = [password_hash(user), two_factor::identity(user)];
    state.encrypter.keys().any(|key| hmac::verify(key, parts, fingerprint))
}

fn password_hash<U: Authenticatable>(user: &U) -> &[u8] {
    user.auth_password().map_or("", |hash| hash.as_str()).as_bytes()
}

fn now() -> u64 {
    crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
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
