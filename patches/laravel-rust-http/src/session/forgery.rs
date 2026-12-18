//! Cross-site request forgery (CSRF) protection.

use http::{Method, header};
use subtle::ConstantTimeEq;

use super::{Session, session_cookie};
use crate::cookie::{decrypt_value, to_header};
use crate::error::{Result, abort_with};
use crate::http::request::{BodyKind, within_body_timeout};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

const XSRF_COOKIE: &str = "XSRF-TOKEN";

/// The `403` error that [`PreventRequestForgery`] returns when a request's CSRF token is missing
/// or doesn't match the session's. Its response includes the `X-CSRF-Error: token-mismatch`
/// header so frontend clients can tell it apart from other `403` responses.
///
/// Match this type in [`Errors::render`](crate::errors::Errors::render) or
/// [`Errors::respond`](crate::errors::Errors::respond) to handle expired forms without catching
/// other `403` responses, such as authorization denials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, laravel_core::errors::Status)]
#[error("CSRF token mismatch.")]
#[status(403)]
pub struct TokenMismatch;

/// Rejects cross-site requests that change state, with a `403` [`TokenMismatch`] response and an
/// `X-CSRF-Error: token-mismatch` header.
///
/// `GET`, `HEAD`, and `OPTIONS` requests always pass. Any other request passes when the browser
/// says it comes from the same origin, with `Sec-Fetch-Site: same-origin`. Otherwise, the request
/// must carry the session's CSRF token in one of three places: a `_token` field, an
/// `X-CSRF-TOKEN` header, or the `X-XSRF-TOKEN` header that JavaScript clients, including
/// Inertia, send from the `XSRF-TOKEN` cookie. Precognition responses leave that cookie unchanged.
///
/// `PreventRequestForgery` reads the session, so it must run after
/// [`StartSession`](super::StartSession), as it does in the `web` group. Without a session, it
/// responds with a `500`.
///
/// When a request carries more than one token, the `_token` field wins, then `X-CSRF-TOKEN`, then
/// `X-XSRF-TOKEN`. The middleware looks for `_token` only in form and JSON bodies. It never reads
/// the body of a route without a body limit, such as a route with
/// [`LimitBody::none`](crate::http::middleware::LimitBody::none), so send the token in a header
/// for those routes. In a multipart form, the middleware reads a `_token` field that comes before
/// the first file without consuming the upload. A `_token` after a file counts only when the
/// request has no token header.
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::PreventRequestForgery;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct PreventRequestForgery {
    except: Vec<String>,
    origin_only: bool,
    allow_same_site: bool,
}

impl PreventRequestForgery {
    /// Protect every path, with the CSRF token as a fallback when the origin check fails. This is
    /// the default in the `web` group.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Leave these paths unprotected. A `*` is a wildcard, as in `webhooks/*`. Leading and
    /// trailing slashes don't matter.
    #[must_use]
    pub fn except<I, S>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.except.extend(paths.into_iter().map(Into::into));
        self
    }

    /// Check only `Sec-Fetch-Site`, with no CSRF token fallback, and stop setting the `XSRF-TOKEN`
    /// cookie. A request that fails the check gets a `403`.
    ///
    /// Browsers send `Sec-Fetch-Site` only over HTTPS, so with this setting, every state-changing
    /// request over plain HTTP fails.
    #[must_use]
    pub const fn origin_only(mut self) -> Self {
        self.origin_only = true;
        self
    }

    /// Also accept `Sec-Fetch-Site: same-site`, for requests from other subdomains of the same
    /// site.
    #[must_use]
    pub const fn allow_same_site(mut self) -> Self {
        self.allow_same_site = true;
        self
    }

    fn has_valid_origin(&self, request: &Request) -> Result<bool> {
        match request.header("sec-fetch-site") {
            Some("same-origin") => Ok(true),
            Some("same-site") if self.allow_same_site => Ok(true),
            _ if self.origin_only => Err(abort_with(403, "Origin mismatch.")),
            _ => Ok(false),
        }
    }

    async fn tokens_match(request: &mut Request, session: &Session) -> Result<bool> {
        let timeout = *request.shared_config().server.body_timeout;
        let token = within_body_timeout(timeout, Self::token(request)).await?;

        Ok(token.is_some_and(|token| bool::from(token.as_bytes().ct_eq(session.token().as_bytes()))))
    }

    async fn token(request: &mut Request) -> Result<Option<String>> {
        let may_read_body = request.max_body().is_some();
        let is_unread_multipart = request.has_unread_multipart();

        let field = if is_unread_multipart {
            request.peek_field("_token").await?
        } else {
            if may_read_body && request.body_kind() != BodyKind::Other {
                request.load_input().await?;
            }
            input_token(request)
        };

        if let Some(token) = field.filter(|token| !token.is_empty()) {
            return Ok(Some(token));
        }
        if let Some(token) = request.header("x-csrf-token").filter(|token| !token.is_empty()) {
            return Ok(Some(token.to_owned()));
        }
        if let Some(token) = xsrf_token(request)? {
            return Ok(Some(token));
        }

        if is_unread_multipart && may_read_body {
            request.load_input().await?;
            return Ok(input_token(request));
        }

        Ok(None)
    }
}

impl Middleware for PreventRequestForgery {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let session = request.extension::<Session>().cloned().ok_or_else(|| {
            crate::error::fail("PreventRequestForgery needs a session: it must run after StartSession")
        })?;

        let is_reading = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        let is_excepted = self.except.iter().any(|pattern| request.resembles(pattern));

        let allowed = is_reading
            || is_excepted
            || self.has_valid_origin(&request)?
            || Self::tokens_match(&mut request, &session).await?;

        if !allowed {
            return Err(TokenMismatch.into());
        }

        let refresh_cookie = !self.origin_only && !request.is_precognitive();
        let config = request.shared_config();
        let mut response = next.run(request).await;

        // JavaScript reads this non-HttpOnly cookie and sends its token back in X-XSRF-TOKEN...
        if refresh_cookie {
            let cookie = session_cookie(&config, XSRF_COOKIE, session.token())
                .http_only(false)
                .build();

            if let Some(value) = to_header(&cookie) {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
        }

        Ok(response)
    }
}

fn input_token(request: &Request) -> Option<String> {
    request.top_level_string("_token")
}

fn xsrf_token(request: &Request) -> Result<Option<String>> {
    let Some(encrypted) = request.header("x-xsrf-token") else {
        return Ok(None);
    };

    // Validate the encrypted cookie's name prefix so only the XSRF-TOKEN cookie's value is accepted...
    Ok(decrypt_value(XSRF_COOKIE, encrypted, request.encrypter()?))
}
