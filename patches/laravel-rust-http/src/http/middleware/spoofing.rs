//! Method spoofing, which lets HTML forms send `PUT`, `PATCH`, and `DELETE` requests.

use http::Method;

use crate::error::Result;
use crate::http::request::{BodyKind, within_body_timeout};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response, header};

/// Lets HTML forms send `PUT`, `PATCH`, and `DELETE` requests through a hidden `_method` field,
/// even though a form can only send `GET` and `POST`:
///
/// ```html
/// <form method="POST" action="/posts/1">
///     <input type="hidden" name="_method" value="DELETE">
/// </form>
/// ```
///
/// The field may be in a URL-encoded or `multipart/form-data` body, or in the query string.
/// JavaScript clients may send the `X-HTTP-Method-Override` header instead, and the header wins
/// over the field. The value may be in any letter case. Only a `POST` request changes its method,
/// and only into one of those three methods, so
/// [`PreventRequestForgery`](crate::session::PreventRequestForgery) still checks the request.
///
/// `SpoofMethods` is global middleware, so it runs before routing. In a multipart form, it reads
/// only the fields before the first file and leaves the whole body for the route, so put `_method`
/// before the form's file inputs. It doesn't read `_method` from a URL-encoded body that has no
/// `Content-Length` or is larger than the global [`LimitBody`](super::LimitBody), which defaults to
/// 2 MB. For those requests, send the header, or put `_method` in the query string.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpoofMethods;

impl Middleware for SpoofMethods {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if request.method() == Method::POST
            && let Some(method) = spoofed_in_time(&mut request).await?
        {
            *request.method_mut() = method;
        }

        Ok(next.run(request).await)
    }
}

async fn spoofed_in_time(request: &mut Request) -> Result<Option<Method>> {
    let timeout = *request.shared_config().server.body_timeout;

    within_body_timeout(timeout, spoofed(request)).await
}

async fn spoofed(request: &mut Request) -> Result<Option<Method>> {
    if let Some(method) = request.header("x-http-method-override") {
        return Ok(spoofable(method));
    }

    if let Some(method) = request.peek_field("_method").await? {
        return Ok(spoofable(&method));
    }

    if request.body_kind() == BodyKind::Form && is_within_limit(request) {
        request.load_input().await?;
    }

    let method = request
        .top_level_string("_method")
        .or_else(|| request.query_param("_method"));

    Ok(method.as_deref().and_then(spoofable))
}

fn is_within_limit(request: &Request) -> bool {
    let length = request
        .header(header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<usize>().ok());

    match (request.max_body(), length) {
        (None, _) => true,
        (Some(max), Some(length)) => length <= max,
        (Some(_), None) => false,
    }
}

fn spoofable(method: &str) -> Option<Method> {
    Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .ok()
        .filter(|method| matches!(*method, Method::PUT | Method::PATCH | Method::DELETE))
}
