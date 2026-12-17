//! Events for registration, authentication, password resets, and email verification.
//!
//! The events that carry a user are generic over the user type, so a listener names its own:
//!
//! ```
//! # use laravel::auth::Authenticatable;
//! # use laravel::hash::PasswordHash;
//! # #[derive(Clone)] pub struct User { pub email: String }
//! # impl Authenticatable for User {
//! #     type Id = u64;
//! #     fn auth_id(&self) -> u64 { 1 }
//! #     fn auth_password(&self) -> Option<&PasswordHash> { None }
//! #     fn remember_token(&self) -> Option<&str> { None }
//! # }
//! use laravel::Application;
//! use laravel::auth::events::{LoggedIn, LoginFailed};
//! use laravel::event::Event;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<LoggedIn<User>>| async move {
//!         tracing::info!(email = %event.user.email, remember = event.remember, "A user logged in");
//!     });
//!     events.listen(|event: Event<LoginFailed<User>>| async move {
//!         tracing::warn!(login = %event.login, "A login failed");
//!     });
//! });
//! ```
//!
//! Authenticating through a [`RequestGuard`](super::RequestGuard) or setting a user with
//! [`TestRequest::acting_as`](crate::testing::TestRequest::acting_as) doesn't fire login events.
//! For events Laravel dispatches automatically, it reports listener errors and panics without
//! interrupting authentication. This also applies to listeners that run after a transaction commits.

use std::net::IpAddr;

use crate::time::ExactDuration;

/// Dispatch this event in your registration handler after creating the account.
///
/// ```no_run
/// use laravel::auth::events::Registered;
///
/// # async fn registered<U: laravel::auth::Authenticatable>(user: U) -> laravel::Result<()> {
/// laravel::event::dispatch(Registered { user }).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct Registered<U> {
    /// The newly registered user.
    pub user: U,
}

/// Dispatched when [`PendingAttempt::throttle`](super::PendingAttempt::throttle) blocks a login
/// before the guard checks the credentials.
#[derive(Clone, Debug)]
pub struct LoginThrottled {
    /// The login the user entered.
    pub login: String,
    /// The client IP address used to limit attempts.
    pub ip: IpAddr,
    /// How long the user must wait before trying again.
    pub retry_after: ExactDuration,
}

/// Dispatched just before [`Auth::attempt`](super::Auth::attempt) checks the credentials.
#[derive(Clone, Debug)]
pub struct AttemptingLogin {
    /// The login the user entered, such as their email address. The event doesn't hold the
    /// password.
    pub login: String,
    /// Whether the attempt remembers the user with a cookie.
    pub remember: bool,
}

/// Dispatched when [`Auth::attempt`](super::Auth::attempt) or [`Auth::validate`](super::Auth::validate)
/// finds that the credentials are valid, before the user is logged in.
#[derive(Clone, Debug)]
pub struct CredentialsValidated<U> {
    /// The user whose credentials are valid.
    pub user: U,
}

/// Dispatched when [`Auth::attempt`](super::Auth::attempt) fails because the credentials are
/// wrong.
///
/// A listener that does slow work only when `user` is `Some` makes failed logins for existing
/// accounts take longer, which tells an attacker which logins have accounts.
#[derive(Clone, Debug)]
pub struct LoginFailed<U> {
    /// The user that the login belongs to, or `None` when no user has it.
    pub user: Option<U>,
    /// The login the user entered, such as their email address. The event doesn't hold the
    /// password.
    pub login: String,
}

/// Dispatched when a user logs in through [`Auth::login`](super::Auth::login) or
/// [`Auth::attempt`](super::Auth::attempt), or when a remember cookie logs them back in.
#[derive(Clone, Debug)]
pub struct LoggedIn<U> {
    /// The user who logged in.
    pub user: U,
    /// Whether the user is remembered with a cookie. A login through a remember cookie is `true`.
    pub remember: bool,
}

/// Dispatched when a request loads its user from the session, and after
/// [`Auth::login`](super::Auth::login) or [`Auth::attempt`](super::Auth::attempt) logs a user in.
#[derive(Clone, Debug)]
pub struct UserAuthenticated<U> {
    /// The logged-in user.
    pub user: U,
}

/// Dispatched when [`Auth::logout`](super::Auth::logout) logs a user out.
#[derive(Clone, Debug)]
pub struct LoggedOut<U> {
    /// The user who logged out.
    pub user: U,
}

/// Dispatched when [`Auth::logout_current_device`](super::Auth::logout_current_device) logs a
/// user out of the current device, or when a session's user changed their password elsewhere, so
/// the session no longer logs them in.
#[derive(Clone, Debug)]
pub struct CurrentDeviceLoggedOut<U> {
    /// The user who logged out.
    pub user: U,
}

/// Dispatched when [`Auth::update_password`](super::Auth::update_password) logs a user out of
/// their other devices.
#[derive(Clone, Debug)]
pub struct OtherDevicesLoggedOut<U> {
    /// The user, with their new password hash.
    pub user: U,
}

/// Dispatched after Laravel sends a password reset link or queues the email.
#[derive(Clone, Debug)]
pub struct PasswordResetLinkSent<U> {
    /// The user who requested the link.
    pub user: U,
}

/// Dispatched after a user resets their password with a reset token.
#[derive(Clone, Debug)]
pub struct PasswordReset<U> {
    /// The user with their new password hash.
    pub user: U,
}

/// Dispatched when a user verifies a previously unverified email address.
#[derive(Clone, Debug)]
pub struct EmailVerified<U> {
    /// The user with their verified email address.
    pub user: U,
}
