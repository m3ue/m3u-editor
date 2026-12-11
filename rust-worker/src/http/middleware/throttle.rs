//! Laravel's `throttle:{max},{minutes},{prefix}` middleware on the editor's cache: the
//! prefix and the route's (empty) domain and the client's address, counted per window. A
//! request over the limit goes back to the editor, whose own throttle answers it.

use laravel::prelude::*;

use crate::http::response::editor;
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
    if rate_limiter::too_many_attempts(&key, max_attempts).await {
        return Some(editor(request));
    }
    rate_limiter::hit(&key, decay_minutes * 60, app_time::instant()).await;
    None
}
