//! Responses as the editor's controllers build them.

use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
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

/// `JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES`, as Laravel renders an exception.
pub(crate) fn pretty_json(status: u16, body: &serde_json::Value) -> Response {
    let mut out = Vec::new();
    let mut serializer =
        serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b"    "));
    if serde::Serialize::serialize(body, &mut serializer).is_err() {
        out = b"{}".to_vec();
    }
    let mut response =
        Response::new(out).with_status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

/// `response($text, $status)`: a plain body as Laravel sends it, as HTML.
pub(crate) fn php_text(status: u16, body: &str) -> Response {
    let mut response = Response::new(body.to_owned())
        .with_status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=UTF-8"),
    );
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

/// `redirect($url)` / `Redirect::to($url)`: Symfony's `RedirectResponse` (a 302 with its HTML
/// body), optionally cacheable by the client (`setPrivate()->setMaxAge()`).
pub(crate) fn redirect(url: &str, private_max_age: Option<u32>) -> Response {
    let escaped = url
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&#039;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let body = format!(
        "<!DOCTYPE html>\n<html>\n    <head>\n        <meta charset=\"UTF-8\" />\n        <meta http-equiv=\"refresh\" content=\"0;url='{escaped}'\" />\n\n        <title>Redirecting to {escaped}</title>\n    </head>\n    <body>\n        Redirecting to <a href=\"{escaped}\">{escaped}</a>.\n    </body>\n</html>"
    );
    let mut response = Response::new(body).with_status(StatusCode::FOUND);
    if let Ok(location) = HeaderValue::from_str(url) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Some(max_age) = private_max_age
        && let Ok(value) = HeaderValue::from_str(&format!("max-age={max_age}, private"))
    {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    response
}

/// `Request::expectsJson()`: an AJAX request accepting anything, or one that wants JSON.
pub(crate) fn expects_json(request: &Request) -> bool {
    let accept = request.header("accept").unwrap_or("");
    let first = accept
        .split(',')
        .next()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let wants_json = first.contains("/json") || first.contains("+json");
    let ajax = request.header("x-requested-with") == Some("XMLHttpRequest");
    let any = first.is_empty() || first == "*/*" || first == "*";
    (ajax && request.header("x-pjax").is_none() && any) || wants_json
}
