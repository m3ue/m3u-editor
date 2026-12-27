//! The `Secure` attribute of the cookies a response sets.

use laravel::http::{HeaderValue, Middleware, Next, header};
use laravel::prelude::*;

/// Cookies are HTTPS-only for the visitors who connect over HTTPS, as with the PHP app's unset
/// `session.secure`. The framework goes by `APP_URL` instead, so with an `https` one, a browser
/// on the container's plain `http://IP:PORT` drops the session cookie and every form it sends is
/// a CSRF token mismatch. `SESSION_SECURE_COOKIE` still decides for every request when it's set.
pub(crate) struct SecureCookies;

impl Middleware for SecureCookies {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let https = crate::http::base_url::is_https(&request);
        let mut response = next.run(request).await;
        if laravel::config().session.secure.is_some() {
            return Ok(response);
        }
        let cookies: Vec<HeaderValue> = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|cookie| with_secure(cookie, https))
            .collect();
        let headers = response.headers_mut();
        headers.remove(header::SET_COOKIE);
        for cookie in cookies {
            headers.append(header::SET_COOKIE, cookie);
        }
        Ok(response)
    }
}

/// The `Set-Cookie` value with the `Secure` attribute, or without it.
fn with_secure(cookie: &HeaderValue, secure: bool) -> HeaderValue {
    let Ok(value) = cookie.to_str() else {
        return cookie.clone();
    };
    let mut parts: Vec<&str> = value
        .split(';')
        .map(str::trim)
        .enumerate()
        .filter(|(index, part)| *index == 0 || !part.eq_ignore_ascii_case("secure"))
        .map(|(_, part)| part)
        .collect();
    if secure {
        parts.push("Secure");
    }
    HeaderValue::from_str(&parts.join("; ")).unwrap_or_else(|_| cookie.clone())
}
