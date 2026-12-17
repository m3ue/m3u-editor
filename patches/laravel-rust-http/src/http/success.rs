use crate::http::{IntoResponse, Response};
use http::StatusCode;
use serde::Serialize;

use super::Json;

/// A `201 Created` response with a JSON body, usually the resource a handler just stored.
///
/// ```
/// use laravel::http::Created;
/// # #[derive(serde::Serialize)] struct User { id: u64 }
///
/// async fn store() -> Created<User> {
///     // ...
///     Created(User { id: 1 })
/// }
/// ```
///
/// To say where the new resource lives, add a `Location` header with
/// [`IntoResponse::with_header`](crate::http::IntoResponse::with_header).
#[derive(Debug, Clone, Copy, Default)]
#[must_use = "a response does nothing unless it is returned"]
pub struct Created<T>(pub T);

impl<T: Serialize> IntoResponse for Created<T> {
    fn into_response(self) -> Response {
        (StatusCode::CREATED, Json(self.0)).into_response()
    }
}

/// A `204 No Content` response, with no body, usually after a handler deletes or updates a
/// resource.
///
/// ```
/// use laravel::http::NoContent;
///
/// async fn destroy() -> NoContent {
///     // ...
///     NoContent
/// }
/// ```
#[derive(Debug, Clone, Copy, Default)]
#[must_use = "a response does nothing unless it is returned"]
pub struct NoContent;

impl IntoResponse for NoContent {
    fn into_response(self) -> Response {
        StatusCode::NO_CONTENT.into_response()
    }
}
