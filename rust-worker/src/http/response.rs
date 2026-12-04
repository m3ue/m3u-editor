//! Responses as the editor's controllers build them.

use laravel::http::{HeaderValue, Request, Response, StatusCode, header};
use serde::Serialize;

use crate::support::json::json_encode_ascii;

/// `response()->json($data, $status)`: `json_encode()` with no flags (escaped `/` and
/// `\uXXXX` for non-ASCII).
pub(crate) fn php_json(status: u16, data: &impl Serialize) -> Response {
    let mut response = Response::new(json_encode_ascii(data))
        .with_status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// Hands the request back to the editor: the container's nginx answers an `X-Accel-Redirect`
/// to its internal `/@php` location by running PHP for the same request (same URI, headers
/// and query), so the client gets the editor's own response.
pub(crate) fn editor(request: &Request) -> Response {
    let target = match request.uri().query() {
        Some(query) if !query.is_empty() => format!("/@php?{query}"),
        _ => "/@php".to_owned(),
    };
    let mut response = Response::new("");
    if let Ok(value) = HeaderValue::from_str(&target) {
        response
            .headers_mut()
            .insert(header::HeaderName::from_static("x-accel-redirect"), value);
    }
    response
}
