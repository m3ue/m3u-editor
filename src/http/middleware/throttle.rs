//! Laravel's `throttle:{max},{minutes},{prefix}` middleware on the editor's cache: the
//! prefix and the route's (empty) domain and the client's address, counted per window. A
//! request over the limit gets its `ThrottleRequestsException`, a 429.

use laravel::http::{HeaderValue, header};
use laravel::prelude::*;

use crate::http::exceptions;
use crate::support::{app_time, hash, php_cache::rate_limiter};

/// `ThrottleRequests::handle()`: `None` lets the request through (and counts it).
pub(crate) async fn throttle(
    request: &Request,
    max_attempts: i64,
    decay_minutes: u64,
    prefix: &str,
) -> Option<Response> {
    // `resolveRequestSignature()`: no user on these routes, so the domain and the IP
    let key = format!("{prefix}{}", hash::sha1(&format!("|{}", request.ip())));
    throttle_key(request, &key, max_attempts, decay_minutes * 60).await
}

/// The limiter for a key of its own: `None` lets the request through (and counts it), else
/// the `ThrottleRequestsException`, a 429 with its headers.
pub(crate) async fn throttle_key(
    request: &Request,
    key: &str,
    max_attempts: i64,
    decay_seconds: u64,
) -> Option<Response> {
    let now = app_time::instant();
    if rate_limiter::too_many_attempts(key, max_attempts).await {
        let retry_after = rate_limiter::available_in(key, now).await;
        let mut response = exceptions::abort(request, 429, "Too Many Attempts.");
        let headers = response.headers_mut();
        for (name, value) in [
            ("x-ratelimit-limit", max_attempts),
            ("x-ratelimit-remaining", 0),
            ("retry-after", retry_after),
            ("x-ratelimit-reset", now.as_second() + retry_after),
        ] {
            if let Ok(value) = HeaderValue::from_str(&value.to_string()) {
                headers.insert(header::HeaderName::from_static(name), value);
            }
        }
        return Some(response);
    }
    rate_limiter::hit(key, decay_seconds, now).await;
    None
}
