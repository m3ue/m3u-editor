use std::borrow::Cow;
use std::future::Future;

use http::StatusCode;

use crate::error::{Result, abort, abort_with};
use crate::http::IntoStatusCode;

/// The message of a denial that doesn't give one, with a `403`.
const UNAUTHORIZED: &str = "This action is unauthorized.";

/// A policy's decision, including the response that a denial produces.
///
/// Return `Access` from a [policy](super::policy) method to tell the user why the action was
/// denied, or to hide a record behind a `404`. A method that only allows or denies can return
/// `bool` instead.
///
/// ```
/// use laravel::auth::Access;
///
/// # struct User { id: i64 } struct Post { user_id: i64 }
/// fn update(user: &User, post: &Post) -> Access {
///     if user.id == post.user_id {
///         Access::allow()
///     } else {
///         Access::deny("You do not own this post.")
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access(Option<Denial>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Denial {
    /// A `403` with this message.
    Forbidden(Cow<'static, str>),
    /// This status, with the status's own message.
    Status(StatusCode),
}

impl Access {
    /// Allows the action.
    pub fn allow() -> Self {
        Self(None)
    }

    /// Denies the action with a `403` and this message.
    pub fn deny(message: impl Into<String>) -> Self {
        Self(Some(Denial::Forbidden(Cow::Owned(message.into()))))
    }

    /// Denies the action with this status, such as `401`, and the status's own message.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    pub fn deny_with_status(status: impl IntoStatusCode) -> Self {
        Self(Some(Denial::Status(status.into_status_code())))
    }

    /// Denies the action with a `404`, as if the record didn't exist.
    pub fn deny_as_not_found() -> Self {
        Self::deny_with_status(StatusCode::NOT_FOUND)
    }

    /// Returns whether the action is allowed.
    pub fn allowed(&self) -> bool {
        self.0.is_none()
    }

    /// Returns `Ok` when the action is allowed.
    ///
    /// # Errors
    ///
    /// Returns the error that renders the denial when the action is denied. The error is a `403`
    /// with "This action is unauthorized." unless the denial gives another status or message.
    #[track_caller]
    pub fn authorize(self) -> Result<()> {
        match self.0 {
            None => Ok(()),
            Some(Denial::Forbidden(message)) => Err(abort_with(StatusCode::FORBIDDEN, message)),
            Some(Denial::Status(status)) => Err(abort(status)),
        }
    }
}

impl From<bool> for Access {
    fn from(allowed: bool) -> Self {
        if allowed {
            Self::allow()
        } else {
            Self(Some(Denial::Forbidden(Cow::Borrowed(UNAUTHORIZED))))
        }
    }
}

/// What a [policy](super::policy) method returns: `bool`, [`Access`], or a `laravel::Result` of
/// either.
pub trait Decision: Send {
    /// Converts the decision into an [`Access`].
    ///
    /// # Errors
    ///
    /// Returns the policy method's error when the method failed to decide.
    fn into_access(self) -> Result<Access>;

    /// The decision that a policy's `before` made, in the method's return type.
    #[doc(hidden)]
    fn __before(allowed: bool) -> Self;
}

impl Decision for bool {
    fn into_access(self) -> Result<Access> {
        Ok(self.into())
    }

    fn __before(allowed: bool) -> Self {
        allowed
    }
}

impl Decision for Access {
    fn into_access(self) -> Result<Access> {
        Ok(self)
    }

    fn __before(allowed: bool) -> Self {
        allowed.into()
    }
}

impl<T: Decision> Decision for Result<T> {
    fn into_access(self) -> Result<Access> {
        self?.into_access()
    }

    fn __before(allowed: bool) -> Self {
        Ok(T::__before(allowed))
    }
}

/// A policy method that [`can`](Authorizable::can) and [`authorize`](Authorizable::authorize)
/// check for a `U`, with the method's other arguments as `Args`.
///
/// Laravel implements `Ability` for every function whose first parameter is `&U` or
/// `Option<&U>`, that takes up to three more parameters, and that returns a [`Decision`] or a
/// `Send` future of one. `Args` is `()` when there are no more parameters, the argument itself
/// when there is one, and a tuple when there are two or three. `M` only tells the implementations
/// apart, so you never name it.
///
/// A method that takes `&U` denies a guest without running. A method that takes `Option<&U>` also
/// runs for guests, with `None`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a policy method that checks a `{U}` with the arguments `{Args}`",
    note = "a policy method takes `&{U}` or `Option<&{U}>`, then its other arguments, and returns `bool`, `Access`, or a `laravel::Result` of either; an async method's future must be `Send`",
    note = "pass a method's other arguments as `()` for none, the argument for one, and a tuple for more"
)]
pub trait Ability<U, Args, M>: Copy + Send + Sync {
    /// Runs the method for this user, or for a guest when `user` is `None`.
    fn check(self, user: Option<&U>, args: Args) -> impl Future<Output = Result<Access>> + Send;
}

macro_rules! abilities {
    ($sync:ident, $async:ident, $guest_sync:ident, $guest_async:ident, $future:ident, $guest_future:ident, ($($arg:ident $value:ident),*), $args:ty, $pattern:pat) => {
        #[doc(hidden)]
        #[derive(Debug)]
        pub enum $sync {}
        #[doc(hidden)]
        #[derive(Debug)]
        pub enum $async {}
        #[doc(hidden)]
        #[derive(Debug)]
        pub enum $guest_sync {}
        #[doc(hidden)]
        #[derive(Debug)]
        pub enum $guest_async {}

        /// Names an async method's future for each user lifetime, so that the bound can require
        /// the future to be `Send`.
        #[doc(hidden)]
        pub trait $future<'u, U: 'u, $($arg),*>: Fn(&'u U, $($arg),*) -> Self::Fut {
            type Fut: Future<Output = Self::Out> + Send;
            type Out: Decision;
        }

        impl<'u, U: 'u, $($arg,)* F, Fut> $future<'u, U, $($arg),*> for F
        where
            F: Fn(&'u U, $($arg),*) -> Fut,
            Fut: Future + Send,
            Fut::Output: Decision,
        {
            type Fut = Fut;
            type Out = Fut::Output;
        }

        #[doc(hidden)]
        pub trait $guest_future<'u, U: 'u, $($arg),*>: Fn(Option<&'u U>, $($arg),*) -> Self::Fut {
            type Fut: Future<Output = Self::Out> + Send;
            type Out: Decision;
        }

        impl<'u, U: 'u, $($arg,)* F, Fut> $guest_future<'u, U, $($arg),*> for F
        where
            F: Fn(Option<&'u U>, $($arg),*) -> Fut,
            Fut: Future + Send,
            Fut::Output: Decision,
        {
            type Fut = Fut;
            type Out = Fut::Output;
        }

        impl<U: Sync, $($arg: Send,)* F, R> Ability<U, $args, $sync> for F
        where
            F: Fn(&U, $($arg),*) -> R + Copy + Send + Sync,
            R: Decision,
        {
            async fn check(self, user: Option<&U>, $pattern: $args) -> Result<Access> {
                match user {
                    Some(user) => self(user, $($value),*).into_access(),
                    None => Ok(false.into()),
                }
            }
        }

        impl<U: Sync, $($arg: Send,)* F> Ability<U, $args, $async> for F
        where
            F: for<'u> $future<'u, U, $($arg),*> + Copy + Send + Sync,
        {
            async fn check(self, user: Option<&U>, $pattern: $args) -> Result<Access> {
                match user {
                    Some(user) => self(user, $($value),*).await.into_access(),
                    None => Ok(false.into()),
                }
            }
        }

        impl<U: Sync, $($arg: Send,)* F, R> Ability<U, $args, $guest_sync> for F
        where
            F: Fn(Option<&U>, $($arg),*) -> R + Copy + Send + Sync,
            R: Decision,
        {
            async fn check(self, user: Option<&U>, $pattern: $args) -> Result<Access> {
                self(user, $($value),*).into_access()
            }
        }

        impl<U: Sync, $($arg: Send,)* F> Ability<U, $args, $guest_async> for F
        where
            F: for<'u> $guest_future<'u, U, $($arg),*> + Copy + Send + Sync,
        {
            async fn check(self, user: Option<&U>, $pattern: $args) -> Result<Access> {
                self(user, $($value),*).await.into_access()
            }
        }
    };
}

abilities!(
    Sync0,
    Async0,
    GuestSync0,
    GuestAsync0,
    Future0,
    GuestFuture0,
    (),
    (),
    ()
);
abilities!(Sync1, Async1, GuestSync1, GuestAsync1, Future1, GuestFuture1, (A a), A, a);
abilities!(Sync2, Async2, GuestSync2, GuestAsync2, Future2, GuestFuture2, (A a, B b), (A, B), (a, b));
abilities!(Sync3, Async3, GuestSync3, GuestAsync3, Future3, GuestFuture3, (A a, B b, C c), (A, B, C), (a, b, c));

/// A type whose abilities [policies](super::policy) check, such as your user type.
///
/// Every [`Authenticatable`](super::Authenticatable) type implements `Authorizable`. Another
/// type, such as a team, implements it with an empty `impl`:
///
/// ```
/// use laravel::auth::Authorizable;
///
/// pub struct Team {
///     pub projects: usize,
/// }
///
/// impl Authorizable for Team {}
/// ```
///
/// Pass `can` and `authorize` a policy method, followed by the method's other arguments:
///
/// ```
/// # use laravel::auth::{Authorizable, policy};
/// # #[derive(Clone)] pub struct User { pub id: i64 }
/// # impl Authorizable for User {}
/// # pub struct Post { pub user_id: i64 }
/// # pub struct PostPolicy;
/// # #[policy]
/// # impl PostPolicy {
/// #     pub fn update(user: &User, post: &Post) -> bool { user.id == post.user_id }
/// # }
/// # async fn update(user: User, post: Post) -> laravel::Result<()> {
/// if user.can(PostPolicy::update, &post).await? {
///     // ...
/// }
///
/// user.authorize(PostPolicy::update, &post).await?;
/// # Ok(())
/// # }
/// ```
pub trait Authorizable: Sized + Sync {
    /// Whether the policy method allows the action.
    ///
    /// # Errors
    ///
    /// Fails when the policy method fails, such as when a lookup inside it fails. A denial
    /// returns `Ok(false)`, not an error.
    fn can<Args: Send, M>(
        &self,
        ability: impl Ability<Self, Args, M>,
        args: Args,
    ) -> impl Future<Output = Result<bool>> + Send {
        async move { Ok(ability.check(Some(self), args).await?.allowed()) }
    }

    /// Returns `Ok` when the policy method allows the action.
    ///
    /// # Errors
    ///
    /// Returns a `403` with "This action is unauthorized." when the method denies the action,
    /// unless the method returns an [`Access`] with another status or message. Fails with the
    /// method's error when the method fails.
    fn authorize<Args: Send, M>(
        &self,
        ability: impl Ability<Self, Args, M>,
        args: Args,
    ) -> impl Future<Output = Result<()>> + Send {
        async move { ability.check(Some(self), args).await?.authorize() }
    }
}

impl<U: super::Authenticatable> Authorizable for U {}
