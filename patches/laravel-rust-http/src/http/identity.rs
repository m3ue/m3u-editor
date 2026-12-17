//! Access to the request's user for code that sits below authentication and doesn't know the user's type. For
//! example, [`Throttle`](super::middleware::Throttle) counts each user's requests, and the `current_password`
//! validation rule checks the user's password.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Request;
use crate::container::Services;
use crate::error::Result;
use crate::hash::Password;

/// Answers questions about the request's user. Authentication implements this trait, and the application binds
/// the implementation in the container.
pub trait Identify: Send + Sync + 'static {
    /// A key made of the user's type and ID, for code that counts each user, or `None` for a guest. Users of
    /// different types with the same ID get different keys.
    fn user_key<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<String>>>;

    /// Whether the password matches the password of the request's user.
    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>>;
}

/// The key of the request's user, as [`Identify::user_key`] describes it.
pub(crate) async fn user_key(request: &Request) -> Result<Option<String>> {
    identify(request).await?.user_key(request).await
}

/// Whether the password matches the password of the request's user, as [`Identify::check_password`] checks it.
pub(crate) async fn check_password(request: &Request, password: &Password) -> Result<bool> {
    identify(request).await?.check_password(request, password).await
}

async fn identify(request: &Request) -> Result<Arc<dyn Identify>> {
    let services: Services = crate::context::from_request_or_context(&request.parts().extensions, |context| {
        crate::context::Internals::services(context).clone()
    })
    .ok_or_else(|| crate::error::fail("authentication needs the application's services"))?;
    services.resolve::<dyn Identify>().await
}
