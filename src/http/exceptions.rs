//! Laravel's exception handler, as the editor renders an `abort()`, a missing model, a
//! throttled request or an uncaught error: its JSON for a request that wants JSON (and for the
//! Xtream routes), else the error page for the status.

use laravel::http::{HeaderValue, header};
use laravel::prelude::*;
use serde_json::json;

use crate::http::response::{expects_json, pretty_json};
use crate::support::lang;

/// `abort($status, $message)`: the JSON's message is the exception's, and the page is the
/// status's view.
pub(crate) fn abort(request: &Request, status: u16, message: &str) -> Response {
    if expects_json(request) {
        return abort_json(status, message);
    }
    page(request, status, message)
}

/// `abort()` as JSON whatever the request accepts (`shouldRenderJsonWhen()`'s Xtream routes).
pub(crate) fn abort_json(status: u16, message: &str) -> Response {
    pretty_json(status, &json!({ "message": message }))
}

/// `firstOrFail()` / `findOrFail()` finding nothing: `ModelNotFoundException`, rendered as a
/// 404 with its message (the model's class, `App\Models\{model}` unless it names its own
/// namespace, and the ids it looked for).
pub(crate) fn model_not_found(request: &Request, model: &str, ids: &[&str]) -> Response {
    let class = if model.contains('\\') {
        model.to_owned()
    } else {
        format!("App\\Models\\{model}")
    };
    let mut message = format!("No query results for model [{class}]");
    if ids.is_empty() {
        message.push('.');
    } else {
        message.push(' ');
        message.push_str(&ids.join(", "));
    }
    abort(request, 404, &message)
}

/// The 404 of a path no route matches (a route's pattern refusing a parameter).
pub(crate) fn route_not_found(request: &Request) -> Response {
    let path = request.uri().path().trim_start_matches('/');
    abort(request, 404, &format!("The route {path} could not be found."))
}

/// The `signed` middleware's `InvalidSignatureException`.
pub(crate) fn invalid_signature(request: &Request) -> Response {
    abort(request, 403, "Invalid signature.")
}

/// An uncaught exception: a 500 that doesn't say what went wrong (`app.debug` is off).
pub(crate) fn server_error(request: &Request) -> Response {
    abort(request, 500, "Server Error")
}

/// The error page for a status: the editor's own views (`resources/views/errors`) for 404,
/// 429 and 503, Laravel's for the statuses it has views for, else Symfony's generic page.
fn page(request: &Request, status: u16, message: &str) -> Response {
    let body = match status {
        404 => app_page("404 error", request).replace(
            "{{content}}",
            "<h1 class=\"text-4xl font-medium text-white\">404</h1>\n            <p class=\"m-6 text-xl font-medium text-gray-500\">Unable to find the page you are looking for.</p>",
        ),
        503 => app_page("Maintenence mode", request).replace(
            "{{content}}",
            "<p class=\"m-6 text-xl font-medium text-gray-500\">\n                App is currently in maintenence mode, please check back shortly...\n            </p>",
        ),
        429 => {
            let text = if message.is_empty() {
                lang::get("Maximum stream limits have been reached. Please try again later.")
            } else {
                message.to_owned()
            };
            // The view's `@section('message')` block: a blank comment line, then the text
            minimal(
                &lang::get("Max Streams Reached"),
                status,
                &format!("    \n    {}\n", escape(&text)),
            )
        }
        401 | 402 | 403 | 419 | 500 => {
            let title = match status {
                401 => "Unauthorized",
                402 => "Payment Required",
                403 => "Forbidden",
                419 => "Page Expired",
                _ => "Server Error",
            };
            let text = match status {
                403 if !message.is_empty() => lang::get(message),
                _ => lang::get(title),
            };
            minimal(&lang::get(title), status, &escape(&text))
        }
        _ => {
            let text = status_text(status);
            FALLBACK_VIEW
                .replace("{{status}}", &status.to_string())
                .replace("{{text}}", text)
        }
    };
    let mut response =
        Response::new(body).with_status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

/// `errors::minimal` with its sections.
fn minimal(title: &str, status: u16, message: &str) -> String {
    MINIMAL_VIEW
        .replace("%title%", &escape(title))
        .replace("%code%", &status.to_string())
        .replace("%message%", message)
}

/// The editor's page with its title and `url('logo.png')`, for its content.
fn app_page(title: &str, request: &Request) -> String {
    let logo = escape(&format!("{}/logo.png", crate::http::root_url(request)));
    APP_PAGE.replace("{{title}}", title).replace("{{logo}}", &logo)
}

/// Blade's `{{ }}`: `htmlspecialchars()` with quotes.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&#039;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Symfony's `Response::$statusTexts` for the statuses without a view.
fn status_text(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        422 => "Unprocessable Content",
        423 => "Locked",
        424 => "Failed Dependency",
        428 => "Precondition Required",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        507 => "Insufficient Storage",
        _ => "Internal Server Error",
    }
}

/// Laravel's `errors::minimal` layout.
const MINIMAL_VIEW: &str = include_str!("../../resources/views/errors/minimal.html");

/// Symfony's `HtmlErrorRenderer` page without debug.
const FALLBACK_VIEW: &str = include_str!("../../resources/views/errors/fallback.html");

/// The editor's `errors/404` and `errors/503` views, which share their page.
const APP_PAGE: &str = r#"<!DOCTYPE html>
<html>
<head>
    <title>{{title}}</title>
    <link href="https://unpkg.com/tailwindcss@^2/dist/tailwind.min.css" rel="stylesheet" />
</head>
<body>
    <div class="flex h-screen items-center justify-center bg-gray-900">
        <div class="text-center">
            <img src="{{logo}}" alt="Logo" class="mx-auto mb-6 w-14" />
            {{content}}
        </div>
    </div>
</body>
</html>
"#;
