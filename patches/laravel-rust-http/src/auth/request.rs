use super::{Ability, Auth, Authenticatable};
use crate::error::Result;
use crate::http::Request;

impl Request {
    /// The logged-in user, or `None` for a guest. This is the user that [`Auth`](crate::auth::Auth)
    /// returns. The request loads the user once, so you get the same user here, through `Auth`,
    /// and through [`Authenticated`](crate::auth::Authenticated):
    ///
    /// ```no_run
    /// # use laravel::auth::Authenticatable;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// let user: Option<User> = request.user().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`Auth::user`](crate::auth::Auth::user) does, or when no guard authenticates `U`.
    pub async fn user<U: Authenticatable>(&self) -> Result<Option<U>> {
        Auth::<U>::of(self.parts()).await?.user().await
    }

    /// Whether a user is logged in, either through a [request guard](crate::auth::RequestGuard)
    /// or through the session guard. Unlike [`user`](Self::user), `authenticated` doesn't need the
    /// user's type.
    ///
    /// ```no_run
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// if request.authenticated().await? {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the session guard can't load the user, such as when its provider's query fails.
    pub async fn authenticated(&self) -> Result<bool> {
        Ok(crate::http::identity::user_key(self).await?.is_some())
    }

    /// Whether the policy method allows the request's user to perform the action, checked the way
    /// [`Authorizable::can`](crate::auth::Authorizable::can) checks it. A guest is denied unless
    /// the method takes an `Option<&User>`.
    ///
    /// ```no_run
    /// # use laravel::auth::{Authorizable, policy};
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// # pub struct PostPolicy;
    /// # #[policy] impl PostPolicy { pub fn create(user: &User) -> bool { user.id > 0 } }
    /// # async fn example(request: laravel::http::Request) -> laravel::Result<()> {
    /// let allowed = request.can(PostPolicy::create, ()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when [`user`](Self::user) fails or the policy method fails.
    pub async fn can<U: Authenticatable, Args: Send, M>(
        &self,
        ability: impl Ability<U, Args, M>,
        args: Args,
    ) -> Result<bool> {
        Auth::<U>::of(self.parts()).await?.can(ability, args).await
    }

    /// Returns `Ok` when the policy method allows the request's user to perform the action, as
    /// [`Authorizable::authorize`](crate::auth::Authorizable::authorize) does. A guest gets a
    /// `403` unless the method takes an `Option<&User>`.
    ///
    /// # Errors
    ///
    /// Returns the denial's HTTP error when the policy denies the action. Also fails when
    /// [`user`](Self::user) fails or the policy method fails.
    pub async fn authorize<U: Authenticatable, Args: Send, M>(
        &self,
        ability: impl Ability<U, Args, M>,
        args: Args,
    ) -> Result<()> {
        Auth::<U>::of(self.parts()).await?.authorize(ability, args).await
    }
}
