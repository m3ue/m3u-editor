use std::any::{Any, TypeId};

use super::Authenticatable;

/// A user who verifies their email address before using parts of the application.
///
/// Derive it. The derive reads the `email` and `email_verified_at` fields:
///
/// ```
/// use laravel::auth::{Authenticatable, MustVerifyEmail, RememberToken};
/// use laravel::hash::PasswordHash;
/// use laravel::time::Timestamp;
///
/// #[derive(Clone, Authenticatable, MustVerifyEmail)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub email_verified_at: Option<Timestamp>,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
/// }
/// ```
///
/// Deriving `MustVerifyEmail` turns on email verification for the session guard's users.
/// `EmailVerification` sends and checks verification links, and
/// [`RequireVerifiedEmail`](super::RequireVerifiedEmail) keeps users who haven't verified their
/// email out of routes. The provider records each verification in
/// [`UserProvider::mark_email_as_verified`](super::UserProvider::mark_email_as_verified).
///
/// The email field is a `String`. The verification field is either a `bool` or an `Option` of a
/// [`Timestamp`](crate::time::Timestamp), a [`civil::DateTime`](crate::time::civil::DateTime), or
/// a [`ZonedDateTime`](crate::time::ZonedDateTime). Mark fields with other names with
/// `#[auth(email)]` or `#[auth(email_verified_at)]`. The derive is the only way to implement the
/// trait, because it registers the user type with the session guard. It doesn't support generic
/// structs.
///
/// A struct without one of the two fields doesn't compile:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::MustVerifyEmail)]
/// pub struct User {
///     pub email: String,
/// }
/// ```
///
/// Neither does an implementation written by hand, which the session guard wouldn't know about:
///
/// ```compile_fail
/// # use laravel::auth::{Authenticatable, MustVerifyEmail};
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone, Authenticatable)]
/// # pub struct User { pub id: i64, pub email: String, pub password: Option<PasswordHash>, pub remember_token: Option<laravel::auth::RememberToken> }
/// impl MustVerifyEmail for User {
///     fn email_for_verification(&self) -> &str { &self.email }
///     fn has_verified_email(&self) -> bool { true }
/// }
/// ```
pub trait MustVerifyEmail: Authenticatable + super::__private::DerivedMustVerifyEmail {
    /// The address that verification emails go to. A verification link works only while the user
    /// still has this address.
    fn email_for_verification(&self) -> &str;

    /// Whether the user has verified their email address.
    fn has_verified_email(&self) -> bool;
}

/// A user type that derives [`MustVerifyEmail`]. `#[derive(MustVerifyEmail)]` registers one so
/// that the session guard verifies the emails of users of that type.
#[doc(hidden)]
#[derive(Debug)]
pub struct __VerifiedUser {
    pub user: fn() -> TypeId,
    pub verified: fn(&dyn Any) -> bool,
    pub verify: fn(&mut dyn Any),
}

inventory::collect!(__VerifiedUser);

/// The registration of `U`, when `U` derives [`MustVerifyEmail`].
fn registered<U: 'static>() -> Option<&'static __VerifiedUser> {
    inventory::iter::<__VerifiedUser>
        .into_iter()
        .find(|registered| (registered.user)() == TypeId::of::<U>())
}

/// Returns a function that tells whether a user of type `U` has verified their email, or `None`
/// when `U` doesn't derive [`MustVerifyEmail`].
pub(crate) fn verified_of<U: 'static>() -> Option<fn(&dyn Any) -> bool> {
    registered::<U>().map(|registered| registered.verified)
}

/// Whether the user has verified their email address. A user whose type doesn't derive
/// [`MustVerifyEmail`] counts as verified, as [`RequireVerifiedEmail`](super::RequireVerifiedEmail)
/// counts them.
///
/// Call it where the user type is generic, such as in a package. With a concrete user type, call
/// [`MustVerifyEmail::has_verified_email`] instead.
///
/// ```
/// use laravel::auth::{self, Authenticatable};
///
/// fn greeting<U: Authenticatable>(user: &U) -> &'static str {
///     if auth::has_verified_email(user) {
///         "Welcome back!"
///     } else {
///         "Please verify your email address."
///     }
/// }
/// ```
pub fn has_verified_email<U: Authenticatable>(user: &U) -> bool {
    registered::<U>().is_none_or(|registered| (registered.verified)(user))
}

/// Returns a function that records on a user of type `U` that they verified their email now, or
/// `None` when `U` doesn't derive [`MustVerifyEmail`].
pub fn verify_of<U: 'static>() -> Option<fn(&mut dyn Any)> {
    registered::<U>().map(|registered| registered.verify)
}
