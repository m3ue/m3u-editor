//! Responses as the editor's controllers build them.

use laravel::http::{HeaderValue, Response, StatusCode, header};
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
