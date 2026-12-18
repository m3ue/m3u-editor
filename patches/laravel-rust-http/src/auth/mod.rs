//! `laravel::auth`, which the `laravel-rust` package documents.

pub mod events;
mod guard;
mod middleware;
#[doc(hidden)]
pub mod pages;
mod policy;
mod redirect;
mod request;
mod verification;

use std::any::{Any, type_name};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::ZonedDateTimeArithmetic;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use self::guard::{Auth, Authenticated, PendingAttempt, PendingLogin};
#[doc(hidden)]
pub use self::guard::{AuthCache, RequestUser};
use self::guard::{ErasedGuestUser, ErasedRequestUser};
#[doc(hidden)]
pub use self::middleware::unauthenticated;
pub use self::middleware::{Authenticate, AuthenticateVia, RedirectIfAuthenticated, RequireVerifiedEmail};
pub(crate) use self::middleware::{GuestRejected, redirect_guest};
#[doc(hidden)]
pub use self::pages::Pages;
#[doc(hidden)]
pub use self::pages::{__Page, __PageKind};
pub use self::policy::{Ability, Access, Authorizable, Decision};
#[doc(hidden)]
pub use self::verification::__VerifiedUser;
#[doc(hidden)]
pub use self::verification::verify_of;
pub use self::verification::{MustVerifyEmail, has_verified_email};
use crate::container::{Container, Services};
use crate::context::Internals;
use crate::crypt::{Encrypter, hmac};
use crate::error::Result;
use crate::hash::{self, Password, PasswordHash};
use crate::http::Request;
use crate::http::identity::Identify;
use crate::routing::{HandlerId, RouteHandler};
pub use crate::session::USER_ID_KEY;
pub use laravel_core::auth::RememberToken;
/// Derives [`Authenticatable`](trait@Authenticatable) from a user's `id`, `password`, and
/// `remember_token` fields. The trait's docs describe the field types and `#[auth(..)]` markers.
pub use laravel_rust_http_macros::Authenticatable;
/// Derives [`MustVerifyEmail`](trait@MustVerifyEmail) from a user's `email` and
/// `email_verified_at` fields. The trait's docs describe the field types and `#[auth(..)]` markers.
pub use laravel_rust_http_macros::MustVerifyEmail;
/// Turns an `impl` block's methods into a policy's abilities, which
/// [`can`](Authorizable::can) and [`authorize`](Authorizable::authorize) check.
///
/// ```
/// use laravel::auth::{Access, Authorizable, policy};
///
/// # #[derive(Clone)] pub struct User { pub id: i64, pub is_admin: bool }
/// # impl Authorizable for User {}
/// # pub struct Post { pub user_id: i64, pub published: bool }
/// pub struct PostPolicy;
///
/// #[policy]
/// impl PostPolicy {
///     fn before(user: &User) -> Option<bool> {
///         user.is_admin.then_some(true)
///     }
///
///     pub fn view(user: Option<&User>, post: &Post) -> bool {
///         post.published || user.is_some_and(|user| user.id == post.user_id)
///     }
///
///     pub fn update(user: &User, post: &Post) -> Access {
///         if user.id == post.user_id { Access::allow() } else { Access::deny("You do not own this post.") }
///     }
/// }
/// ```
///
/// Each method takes the user, as `&User` or `Option<&User>`, and up to three more arguments. It
/// returns `bool`, [`Access`], or a `laravel::Result` of either, and may be async. A method that
/// takes `&User` denies guests without running.
///
/// The optional `before` method takes the user, and optionally the ability's name as a `&str`. It
/// runs at the start of every other method when there's a user. `Some(true)` allows the action,
/// `Some(false)` denies it, and `None` lets the method decide. The macro keeps every signature as
/// written and checks that every method's first parameter has the same user type, and that
/// async methods' futures are `Send`.
///
/// A policy checks one type, so a method that takes another doesn't compile:
///
/// ```compile_fail
/// # use laravel::auth::policy;
/// # pub struct User; pub struct Team;
/// pub struct ProjectPolicy;
///
/// #[policy]
/// impl ProjectPolicy {
///     pub fn view(user: &User) -> bool { true }
///     pub fn create(team: &Team) -> bool { true }
/// }
/// ```
///
/// Neither does an async method whose future isn't `Send`:
///
/// ```compile_fail
/// # use laravel::auth::policy;
/// # pub struct User { id: i64 }
/// pub struct PostPolicy;
///
/// #[policy]
/// impl PostPolicy {
///     pub async fn create(user: &User) -> bool {
///         let id = std::rc::Rc::new(user.id);
///         std::future::ready(()).await;
///         *id > 0
///     }
/// }
/// ```
pub use laravel_rust_http_macros::policy;

/// Marks a handler as a page that authentication sends users to.
///
/// - `#[laravel::auth::page(login)]`: the login page, where [`Authenticate`] sends guests.
///   Without it, guests get a `401`.
/// - `#[laravel::auth::page(reset_password)]`: the page that [`Passwords::send_reset_link`] links
///   to. Its route needs a `{token}` parameter, and the link puts the email in the query string.
/// - `#[laravel::auth::page(home)]`: where [`RedirectIfAuthenticated`] sends logged-in users,
///   usually their dashboard. Without it, they go to `/`.
/// - `#[laravel::auth::page(verification_notice)]`: where [`RequireVerifiedEmail`] sends users
///   who haven't verified their email. Without it, they get a `403`.
/// - `#[laravel::auth::page(verify_email)]`: the handler that [`EmailVerification::send_link`]
///   links to, which verifies the email. Its route needs `{id}` and `{hash}` parameters.
///
/// ```
/// #[laravel::auth::page(login)]
/// async fn show_login() -> &'static str {
///     "Log in"
/// }
/// ```
///
/// The attribute doesn't change the function, so route the handler as usual. Laravel finds
/// marked handlers in the application's `app` library crate, and [`AuthConfig::discover`] adds
/// other crates.
///
/// The application fails to start when two handlers are marked as the same page. It also refuses
/// to serve requests, including test requests, in these cases:
///
/// - No route uses a marked handler.
/// - A page's route lacks a parameter that its links fill.
/// - A verification page is marked, but the session guard's user type doesn't derive
///   [`MustVerifyEmail`](trait@MustVerifyEmail).
/// - The user type derives `MustVerifyEmail`, but no handler is marked as the `verify_email` page.
///
/// Console commands still run in these cases.
pub use laravel_rust_http_macros::auth_page as page;

/// The session key of the page a guest tried to visit before logging in.
pub(crate) const INTENDED: &str = "url.intended";

/// Whether `signature` is the keyed hash of `value`, in hex, with the application's current key or
/// a previous one.
pub fn signed(encrypter: &Encrypter, value: &[u8], signature: &str) -> bool {
    encrypter.keys().any(|key| hmac::verify(key, [value], signature))
}

/// A user that can log in.
///
/// Derive it. The derive reads the `id`, `password`, and `remember_token` fields:
///
/// ```
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
/// }
/// ```
///
/// The ID field's type is the [`Id`](Self::Id). The password field is a [`PasswordHash`] or an
/// `Option<PasswordHash>`, and the remember token field is a [`RememberToken`] or an
/// `Option<RememberToken>`. Neither type implements `Serialize`, so a user that derives `Serialize`
/// can't send the hash or the token in a response by accident. Mark fields with other names with
/// `#[auth(id)]`, `#[auth(password)]`, or `#[auth(remember_token)]`:
///
/// ```
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable)]
/// pub struct Member {
///     #[auth(id)]
///     pub member_id: String,
///     #[auth(password)]
///     pub password_hash: PasswordHash,
///     #[auth(remember_token)]
///     pub remember: Option<RememberToken>,
/// }
/// ```
///
/// For a [model](crate::model) user, [`model::Users`](crate::model::Users) finds the user who logs
/// in by the `email` field. To log users in by another field, mark it with `#[auth(username)]`.
///
/// A struct without one of the three fields doesn't compile:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub password: Option<laravel::hash::PasswordHash>,
/// }
/// ```
///
/// Neither does a field of another type:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub password: String,
///     pub remember_token: Option<laravel::auth::RememberToken>,
/// }
/// ```
///
/// To compute these values another way, implement the trait yourself:
///
/// ```
/// use laravel::auth::Authenticatable;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone)]
/// pub struct User {
///     pub id: i64,
///     pub credentials: Option<(PasswordHash, String)>,
/// }
///
/// impl Authenticatable for User {
///     type Id = i64;
///
///     fn auth_id(&self) -> i64 {
///         self.id
///     }
///
///     fn auth_password(&self) -> Option<&PasswordHash> {
///         self.credentials.as_ref().map(|(hash, _)| hash)
///     }
///
///     fn remember_token(&self) -> Option<&str> {
///         self.credentials.as_ref().map(|(_, token)| token.as_str())
///     }
/// }
/// ```
pub trait Authenticatable: Clone + Send + Sync + 'static {
    /// The user's ID, as the session and the remember cookie store it.
    type Id: Serialize + DeserializeOwned + PartialEq + Send + Sync + 'static;

    /// The login form field that [`Auth::attempt`] reports a failed login on. The derive sets it
    /// to the field marked `#[auth(username)]`, or else the email field. When you implement the
    /// trait yourself for a user who logs in by another field, set it to that field's name.
    const LOGIN_FIELD: &'static str = "email";

    /// The ID that [`UserProvider::find`] finds the user by.
    fn auth_id(&self) -> Self::Id;

    /// The user's password hash, or `None` for a user without a password. A user without a
    /// password, such as one who signs in through another service, can't log in with a password.
    ///
    /// The session and the remember cookie keep a fingerprint of the hash. When the hash changes,
    /// every session and remember cookie made before the change stops working.
    fn auth_password(&self) -> Option<&PasswordHash>;

    /// The token that the user's remember cookies hold, if the user has one.
    fn remember_token(&self) -> Option<&str>;
}

/// Finds and updates an application's users, for a guard.
///
/// For a [model](crate::model) user, register the session guard with
/// [`model::Users`](crate::model::Users), which implements this trait. For users stored some other
/// way, or found with conditions such as a suspended account, implement it for a
/// [service](crate::container), such as a `Users` repository, and register the session guard for it
/// with [`AuthConfig::session`]. The container resolves the service when a request first uses the
/// guard.
///
/// ```no_run
/// # #[cfg(feature = "database")] mod example {
/// use laravel::auth::{Authenticatable, UserProvider};
/// use laravel::db;
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, db::FromRow)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<String>,
/// }
/// # impl Authenticatable for User {
/// #     type Id = i64;
/// #     fn auth_id(&self) -> i64 { self.id }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { self.password.as_ref() }
/// #     fn remember_token(&self) -> Option<&str> { self.remember_token.as_deref() }
/// # }
///
/// pub struct Users;
///
/// impl UserProvider for Users {
///     type User = User;
///
///     async fn find(&self, id: &i64) -> laravel::Result<Option<User>> {
///         db::query!("select * from users where id = {id}").select_one_as().await
///     }
///
///     async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
///         db::query!("select * from users where email = {email}").select_one_as().await
///     }
///
///     async fn update_password(&self, user: &User, password: &PasswordHash) -> laravel::Result<()> {
///         let id = user.id;
///         db::query!("update users set password = {password} where id = {id}").update().await?;
///         Ok(())
///     }
///
///     async fn update_remember_token(&self, user: &User, token: &str) -> laravel::Result<()> {
///         let id = user.id;
///         db::query!("update users set remember_token = {token} where id = {id}").update().await?;
///         Ok(())
///     }
/// }
/// # }
/// ```
pub trait UserProvider: Send + Sync + 'static {
    /// The users this provider finds.
    type User: Authenticatable;

    /// Finds the user with this ID, which the session or a remember cookie holds. The guard calls
    /// `find` on every request that asks for the user.
    ///
    /// Add the conditions that a logged-in user must keep meeting here, such as an account that
    /// isn't suspended. When `find` returns `None`, the guard logs the user out.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up, such as when the database is down. A missing user
    /// is `Ok(None)`.
    fn find(&self, id: &<Self::User as Authenticatable>::Id)
    -> impl Future<Output = Result<Option<Self::User>>> + Send;

    /// Finds the user who logs in as `login`, such as by their email address.
    ///
    /// Add the conditions that a user must meet to log in here, such as belonging to the current
    /// tenant, so that a user who doesn't meet them isn't found. These conditions don't log out
    /// users who are already logged in. To log out users who stop meeting a condition, such as
    /// users whose account is suspended, add the condition to [`find`](Self::find) too.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up. A missing user is `Ok(None)`.
    fn find_for_login(&self, login: &str) -> impl Future<Output = Result<Option<Self::User>>> + Send;

    /// Finds the user with this email address, for password resets.
    ///
    /// By default, calls [`find_for_login`](Self::find_for_login) when the user type logs in by
    /// `email` ([`Authenticatable::LOGIN_FIELD`] is `"email"`), and fails otherwise so providers
    /// whose users log in by another field (such as `#[auth(username)]`) don't look up emails in
    /// the wrong column.
    ///
    /// # Errors
    ///
    /// Fails when the user can't be looked up, or when `LOGIN_FIELD` isn't `"email"` and the
    /// provider doesn't override this method. A missing user is `Ok(None)`.
    fn find_by_email(&self, email: &str) -> impl Future<Output = Result<Option<Self::User>>> + Send {
        async move {
            if Self::User::LOGIN_FIELD != "email" {
                return Err(crate::error::fail(format!(
                    "`{}` logs in by `{}`, not `email`, so password resets can't reuse `find_for_login`: \
                     implement `find_by_email` in `impl UserProvider for {}`",
                    type_name::<Self::User>(),
                    Self::User::LOGIN_FIELD,
                    type_name::<Self>(),
                )));
            }

            self.find_for_login(email).await
        }
    }

    /// Stores the user's new password hash.
    ///
    /// # Errors
    ///
    /// Fails when the hash can't be stored.
    fn update_password(&self, user: &Self::User, password: &PasswordHash) -> impl Future<Output = Result<()>> + Send;

    /// Stores the user's new remember token.
    ///
    /// # Errors
    ///
    /// Fails when the token can't be stored.
    fn update_remember_token(&self, user: &Self::User, token: &str) -> impl Future<Output = Result<()>> + Send;

    /// Records that the user has verified their email address, such as by setting
    /// `email_verified_at` to the current time. [`EmailVerification::verify`] calls it for a user
    /// type that derives [`MustVerifyEmail`](trait@MustVerifyEmail).
    ///
    /// ```no_run
    /// # #[cfg(feature = "database")] mod example {
    /// # use laravel::auth::{Authenticatable, UserProvider};
    /// # use laravel::hash::PasswordHash;
    /// # #[derive(Clone)] pub struct User { pub id: i64 }
    /// # impl Authenticatable for User {
    /// #     type Id = i64;
    /// #     fn auth_id(&self) -> i64 { self.id }
    /// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # pub struct Users;
    /// use laravel::db;
    ///
    /// impl UserProvider for Users {
    ///     # type User = User;
    ///     # async fn find(&self, _: &i64) -> laravel::Result<Option<User>> { Ok(None) }
    ///     # async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) }
    ///     # async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> { Ok(()) }
    ///     # async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> { Ok(()) }
    ///     // ...
    ///
    ///     async fn mark_email_as_verified(&self, user: &User) -> laravel::Result<()> {
    ///         let id = user.id;
    ///         let now = laravel::now();
    ///         db::query!("UPDATE users SET email_verified_at = {now} WHERE id = {id}").update().await?;
    ///         Ok(())
    ///     }
    /// }
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the change can't be stored. The default implementation always fails with a
    /// server error that names the provider and tells you to implement this method.
    fn mark_email_as_verified(&self, user: &Self::User) -> impl Future<Output = Result<()>> + Send {
        let _ = user;
        std::future::ready(Err(crate::error::fail(format!(
            "`{}` derives `MustVerifyEmail`, so its provider must store verifications: implement \
                 `mark_email_as_verified` in `impl UserProvider for {}`",
            type_name::<Self::User>(),
            type_name::<Self>(),
        ))))
    }

    /// The column that holds the users' IDs, for rules that skip the logged-in user's row.
    /// [`model::Users`](crate::model::Users) returns the model's key column.
    #[doc(hidden)]
    fn __id_column() -> &'static str {
        "id"
    }

    /// The provider for a request, which the container resolves unless the provider builds itself,
    /// as [`model::Users`](crate::model::Users) does.
    #[doc(hidden)]
    fn __resolve(container: Container) -> impl Future<Output = Result<Arc<Self>>> + Send
    where
        Self: Sized,
    {
        async move { container.resolve::<Self>().await }
    }
}

/// Authenticates a request by the credentials it carries, such as an API key in its
/// `Authorization` header, without a session.
///
/// A request guard is a [service](crate::container). [`Authenticate::via`] resolves it from the
/// container and runs it for each request. [`Auth`] then returns the guard's user in handlers and
/// later middleware.
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::Authenticatable;
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User;
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # #[laravel::container::singleton] pub struct Users;
/// # impl Users { pub async fn find_by_api_key(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) } }
/// # }
/// # use app::{User, Users};
/// use laravel::auth::RequestGuard;
/// use laravel::container::{Inject, singleton};
/// use laravel::http::Request;
///
/// #[singleton]
/// pub struct ApiKeys {
///     #[inject]
///     users: Inject<Users>,
/// }
///
/// impl RequestGuard for ApiKeys {
///     type User = User;
///
///     async fn user(&self, request: &mut Request) -> laravel::Result<Option<User>> {
///         let Some(key) = request.bearer_token() else {
///             return Ok(None);
///         };
///
///         self.users.find_by_api_key(key).await
///     }
/// }
/// ```
pub trait RequestGuard: Send + Sync + 'static {
    /// The users this guard authenticates.
    type User: Authenticatable;

    /// The user the request authenticates as, or `None` when it doesn't authenticate anyone.
    ///
    /// Add verified credentials such as token scopes to [`Request::extensions_mut`] only when
    /// returning `Some`. A fallback guard may authenticate a different user after `None`.
    ///
    /// # Errors
    ///
    /// Return an error to reject the request or report a failed lookup. An error stops
    /// authentication without trying fallback guards, even on routes that allow guests.
    fn user(&self, request: &mut Request) -> impl Future<Output = Result<Option<Self::User>>> + Send;
}

/// The application's session guard and its pages, which
/// [`with_auth`](crate::foundation::ApplicationBuilder::with_auth) registers.
///
/// An application logs users in with one session guard, for one user type. To authenticate requests
/// some other way, such as by an API key, implement a [`RequestGuard`] instead.
#[derive(Default)]
pub struct AuthConfig {
    guard: Option<Arc<dyn ErasedGuard>>,
    marks: pages::Marks,
    remember_for: Option<Duration>,
}

/// Resolves a guard's provider from the container.
pub(crate) type ResolveProvider<U> = fn(Services) -> BoxFuture<'static, Result<Arc<dyn Provider<U>>>>;

impl AuthConfig {
    /// Registers the session guard for the users that provider `P` finds. The guard logs users in
    /// with the session and can remember them with a cookie. When the user type derives
    /// [`MustVerifyEmail`](trait@MustVerifyEmail), the guard also verifies their email addresses.
    ///
    /// # Panics
    ///
    /// Panics when the application already has a session guard.
    #[track_caller]
    pub fn session<P: UserProvider>(&mut self) -> &mut Self {
        if let Some(guard) = &self.guard {
            panic!(
                "the session guard already logs in `{}`: an application has one session guard, so \
                 authenticate other users with a `RequestGuard`",
                guard.user_type()
            );
        }

        self.guard = Some(Arc::new(guard::Definition::<P::User> {
            provider: provider::<P>,
            id_column: P::__id_column(),
            verified: verification::verified_of::<P::User>(),
        }));
        self
    }

    /// Sets how long the session guard's remember cookie lasts, such as `30.days()`. The default is
    /// 400 days, the longest that browsers allow. Once the lifetime passes, the cookie expires and
    /// the guard no longer accepts it, so a remembered user whose session has ended has to log in
    /// again.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// laravel::Application::configure().with_auth(|auth, _| {
    ///     auth.remember_for(30.days());
    /// });
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `lifetime` is shorter than one second.
    #[track_caller]
    pub fn remember_for(&mut self, lifetime: impl Into<ZonedDateTimeArithmetic>) -> &mut Self {
        let lifetime = crate::clock::exact_duration(lifetime);
        assert!(
            lifetime.as_secs() > 0,
            "the remember cookie's lifetime must be at least a second"
        );
        self.remember_for = Some(lifetime);
        self
    }

    /// Adds the handlers that [`#[laravel::auth::page(..)]`](macro@page) marks in another crate,
    /// such as a package. Laravel adds the application's `app` crate itself, and adding the same
    /// crate twice has no effect.
    ///
    /// ```no_run
    /// laravel::Application::configure().with_auth(|auth, _| {
    ///     auth.discover(env!("CARGO_CRATE_NAME"));
    /// });
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if self.marks.discovered.insert(crate_name.to_owned()) {
            for page in inventory::iter::<__Page>
                .into_iter()
                .filter(|page| page.crate_name == crate_name)
            {
                (page.register)(self);
            }
        }
        self
    }

    #[doc(hidden)]
    pub fn __page<H: RouteHandler<T>, T>(&mut self, kind: __PageKind, handler: H, location: &'static str) {
        self.marks.mark(kind, HandlerId::of(handler), location);
    }
}

/// Framework-only helpers on [`AuthConfig`].
pub trait AuthConfigInternals {
    /// Builds the registry, along with any problems with the verification pages.
    ///
    /// # Errors
    ///
    /// Fails with the conflicts when two handlers are marked as the same page.
    fn finish(self) -> std::result::Result<(Registry, Vec<String>), Vec<String>>;
}

impl AuthConfigInternals for AuthConfig {
    fn finish(self) -> std::result::Result<(Registry, Vec<String>), Vec<String>> {
        if !self.marks.conflicts.is_empty() {
            return Err(self.marks.conflicts);
        }

        let verifies_emails = self.guard.as_ref().is_some_and(|guard| guard.verifies_emails());
        let problems = self.marks.pages.check_verification(verifies_emails);

        let registry = Registry {
            guard: self.guard,
            pages: self.marks.pages,
            remember_for: self.remember_for.unwrap_or(guard::DEFAULT_REMEMBER_LIFETIME),
        };

        Ok((registry, problems))
    }
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("session", &self.guard.as_ref().map(|guard| guard.user_type()))
            .field("pages", &self.marks.pages)
            .field("remember_for", &self.remember_for)
            .finish()
    }
}

/// The session guard, if the application has one, and the marked pages, as the container holds them.
pub struct Registry {
    guard: Option<Arc<dyn ErasedGuard>>,
    pub pages: Pages,
    remember_for: Duration,
}

impl fmt::Debug for Registry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Registry").finish_non_exhaustive()
    }
}

/// The session key under which the session guard stores its logged-in user.
pub(crate) const SESSION_KEY: &str = "_auth.web";

impl Registry {
    fn find<U: Authenticatable>(&self) -> Option<Arc<guard::Definition<U>>> {
        let guard = Arc::clone(self.guard.as_ref()?);

        (guard as Arc<dyn Any + Send + Sync>).downcast().ok()
    }

    /// Looks up the session guard's definition for user type `U`.
    ///
    /// # Errors
    ///
    /// Fails when no session guard is registered for `U`.
    pub fn definition<U: Authenticatable>(&self) -> Result<Arc<guard::Definition<U>>> {
        self.find().ok_or_else(no_session_guard::<U>)
    }

    fn guard(&self) -> Result<&Arc<dyn ErasedGuard>> {
        self.guard
            .as_ref()
            .ok_or_else(|| crate::error::fail("there's no session guard: register one with `with_auth`"))
    }

    fn session_guard(&self, request: &Request) -> Option<&Arc<dyn ErasedGuard>> {
        request.extension::<crate::session::Session>()?;
        self.guard.as_ref()
    }
}

/// The request's user is the one a request guard authenticated, or else the session guard's.
impl Identify for Registry {
    /// A request without a request guard's user or a session, such as one to an API route without a guard, is a
    /// guest's.
    fn user_key<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            if let Some(user) = request.extension::<ErasedRequestUser>() {
                return Ok(Some(format!("{}:{}", user.user_type, user.id)));
            }
            let Some(guard) = self.session_guard(request) else {
                return Ok(None);
            };

            let id = guard.user_id(request).await?;

            Ok(id.map(|id| format!("{}:{id}", guard.user_type())))
        })
    }

    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            if let Some(user) = request.extension::<ErasedRequestUser>() {
                return Ok(match &user.password {
                    Some(stored) => hash::check(password, stored).await,
                    None => false,
                });
            }
            if let Some(guard) = self.session_guard(request) {
                return guard.check_password(request, password).await;
            }
            if request.extension::<ErasedGuestUser>().is_some() {
                return Ok(false);
            }

            self.guard()?.check_password(request, password).await
        })
    }
}

/// The error for a user type that the session guard doesn't log in.
fn no_session_guard<U>() -> crate::error::Error {
    crate::error::fail(format!(
        "no session guard logs in `{}`: `with_auth` registers the application's one session guard, as in \
         `auth.session::<Users>()`, and a `RequestGuard` authenticates other user types",
        type_name::<U>()
    ))
}

/// The session guard, without its user type, for the middleware. [`Auth`] downcasts it to its
/// definition.
pub(crate) trait ErasedGuard: Any + Send + Sync {
    /// Whether the request's user is logged in, after logging them in from a remember cookie.
    fn authenticated<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<bool>>;

    /// The name of the guard's user type.
    fn user_type(&self) -> &'static str;

    /// Whether the user type derives [`MustVerifyEmail`].
    fn verifies_emails(&self) -> bool;

    /// The column that holds the users' IDs.
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only the `unique` rule reads it")
    )]
    fn id_column(&self) -> &'static str;

    /// The ID of the request's user, as JSON, or `None` for a guest.
    fn user_id<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<serde_json::Value>>>;

    /// Whether the password matches the request's user's, as [`Auth::check_password`] checks it.
    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>>;

    /// Whether the request's user has verified their email, or `None` for a guest. Users whose type
    /// doesn't derive [`MustVerifyEmail`] count as verified.
    fn email_verified<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<bool>>>;
}

/// The ID of the request's user, as JSON, and the column that holds it, for code that doesn't know
/// the user type, such as the `unique` validation rule. The user is the one that a request guard
/// authenticated, or else the session guard's. When a request guard's user has the session
/// guard's user type, its ID is in that type's ID column. Other users' IDs are in `id`.
///
/// # Errors
///
/// Fails when neither a session guard nor an optional request guard is available, or resolving the
/// authenticated user fails.
#[cfg(feature = "database")]
pub async fn user_id(request: &Request) -> Result<Option<(serde_json::Value, &'static str)>> {
    let registry = services(&request.parts().extensions)?.resolve::<Registry>().await?;

    if let Some(user) = request.extension::<ErasedRequestUser>() {
        let column = match &registry.guard {
            Some(guard) if guard.user_type() == user.user_type => guard.id_column(),
            _ => "id",
        };

        return Ok(Some((user.id.clone(), column)));
    }
    if let Some(guard) = registry.session_guard(request) {
        return Ok(guard.user_id(request).await?.map(|id| (id, guard.id_column())));
    }
    if request.extension::<ErasedGuestUser>().is_some() {
        return Ok(None);
    }

    let guard = registry.guard()?;

    Ok(guard.user_id(request).await?.map(|id| (id, guard.id_column())))
}

/// Returns `Ok(true)` when the request has a logged-in user, for `#[validate(authenticated)]`. A
/// guest gets the error that [`Authenticate`] gives one, which renders as a redirect to the login
/// page or a `401`.
#[doc(hidden)]
pub async fn __authenticated(request: &Request) -> Result<bool> {
    match crate::http::identity::user_key(request).await? {
        Some(_) => Ok(true),
        None => Err(middleware::unauthenticated()),
    }
}

/// The application's services, which authentication resolves its guard and provider from.
///
/// # Errors
///
/// Fails when neither the request extensions nor the active context carry the application's services.
pub fn services(extensions: &http::Extensions) -> Result<Services> {
    crate::context::from_request_or_context(extensions, |context| context.services().clone())
        .ok_or_else(|| crate::error::fail("authentication needs the application's services"))
}

/// A user's ID as a string, as cache keys and links hold it.
///
/// # Errors
///
/// Fails when `id` can't be serialized to JSON.
pub fn id_string<Id: Serialize>(id: &Id) -> Result<String> {
    Ok(match serde_json::to_value(id)? {
        serde_json::Value::String(id) => id,
        id => id.to_string(),
    })
}

fn provider<P: UserProvider>(services: Services) -> BoxFuture<'static, Result<Arc<dyn Provider<P::User>>>> {
    Box::pin(async move { Ok(P::__resolve(services.container()).await? as Arc<dyn Provider<P::User>>) })
}

/// A [`UserProvider`], without its type.
pub trait Provider<U: Authenticatable>: Send + Sync {
    fn find<'a>(&'a self, id: &'a U::Id) -> BoxFuture<'a, Result<Option<U>>>;
    fn find_for_login<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<U>>>;
    fn find_by_email<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<Option<U>>>;
    fn update_password<'a>(&'a self, user: &'a U, password: &'a PasswordHash) -> BoxFuture<'a, Result<()>>;
    fn update_remember_token<'a>(&'a self, user: &'a U, token: &'a str) -> BoxFuture<'a, Result<()>>;
    fn mark_email_as_verified<'a>(&'a self, user: &'a U) -> BoxFuture<'a, Result<()>>;
}

impl<P: UserProvider> Provider<P::User> for P {
    fn find<'a>(&'a self, id: &'a <P::User as Authenticatable>::Id) -> BoxFuture<'a, Result<Option<P::User>>> {
        Box::pin(UserProvider::find(self, id))
    }

    fn find_for_login<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<P::User>>> {
        Box::pin(UserProvider::find_for_login(self, login))
    }

    fn find_by_email<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<Option<P::User>>> {
        Box::pin(UserProvider::find_by_email(self, email))
    }

    fn update_password<'a>(&'a self, user: &'a P::User, password: &'a PasswordHash) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::update_password(self, user, password))
    }

    fn update_remember_token<'a>(&'a self, user: &'a P::User, token: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::update_remember_token(self, user, token))
    }

    fn mark_email_as_verified<'a>(&'a self, user: &'a P::User) -> BoxFuture<'a, Result<()>> {
        Box::pin(UserProvider::mark_email_as_verified(self, user))
    }
}

#[doc(hidden)]
pub mod __private {
    use super::RememberToken;
    use crate::hash::PasswordHash;

    /// What `#[derive(Authenticatable)]` knows about a user's fields beyond the trait, which
    /// [`model::Users`](crate::model::Users) needs to find and update the user.
    #[diagnostic::on_unimplemented(
        message = "`model::Users` finds and updates users of types that derive `Authenticatable`",
        label = "`{Self}` doesn't derive `Authenticatable`"
    )]
    pub trait DerivedAuthenticatable {
        /// The field that a login form's username matches, such as `email`, if the user has one.
        const USERNAME: Option<&'static str>;

        /// The field that holds the user's email address, if the user has one.
        const EMAIL: Option<&'static str>;

        fn set_password(&mut self, password: PasswordHash);

        fn set_remember_token(&mut self, token: String);
    }

    /// The password field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` password field",
        label = "expected `PasswordHash` or `Option<PasswordHash>`"
    )]
    pub trait PasswordField {
        fn password(&self) -> Option<&PasswordHash>;

        fn set_password(&mut self, password: PasswordHash);
    }

    impl PasswordField for PasswordHash {
        fn password(&self) -> Option<&PasswordHash> {
            Some(self)
        }

        fn set_password(&mut self, password: PasswordHash) {
            *self = password;
        }
    }

    impl PasswordField for Option<PasswordHash> {
        fn password(&self) -> Option<&PasswordHash> {
            self.as_ref()
        }

        fn set_password(&mut self, password: PasswordHash) {
            *self = Some(password);
        }
    }

    /// The remember token field types `#[derive(Authenticatable)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be an `Authenticatable` remember token field",
        label = "expected `RememberToken` or `Option<RememberToken>`"
    )]
    pub trait RememberTokenField {
        fn remember_token(&self) -> Option<&str>;

        fn set_remember_token(&mut self, token: String);
    }

    impl RememberTokenField for RememberToken {
        fn remember_token(&self) -> Option<&str> {
            Some(self.as_str())
        }

        fn set_remember_token(&mut self, token: String) {
            *self = token.into();
        }
    }

    impl RememberTokenField for Option<RememberToken> {
        fn remember_token(&self) -> Option<&str> {
            self.as_ref().map(RememberToken::as_str)
        }

        fn set_remember_token(&mut self, token: String) {
            *self = Some(token.into());
        }
    }

    /// Implemented only by `#[derive(MustVerifyEmail)]`, which registers the user type with the
    /// session guard.
    pub trait DerivedMustVerifyEmail {}

    /// The email verification field types `#[derive(MustVerifyEmail)]` accepts.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` can't be a `MustVerifyEmail` verification field",
        label = "expected an `Option` of `Timestamp`, `civil::DateTime`, or `ZonedDateTime`, or a `bool`"
    )]
    pub trait EmailVerifiedField {
        fn verified(&self) -> bool;

        /// Records that the user verified their email now.
        fn verify(&mut self);
    }

    impl EmailVerifiedField for bool {
        fn verified(&self) -> bool {
            *self
        }

        fn verify(&mut self) {
            *self = true;
        }
    }

    impl EmailVerifiedField for Option<crate::time::Timestamp> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now().timestamp());
        }
    }

    impl EmailVerifiedField for Option<crate::time::civil::DateTime> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now().datetime());
        }
    }

    impl EmailVerifiedField for Option<crate::time::ZonedDateTime> {
        fn verified(&self) -> bool {
            self.is_some()
        }

        fn verify(&mut self) {
            *self = Some(crate::now());
        }
    }
}
