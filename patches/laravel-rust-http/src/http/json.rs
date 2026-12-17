use std::ops::{Deref, DerefMut};

use crate::http::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;

use crate::error::Error;

/// A JSON request body deserialized into `T`, or a JSON response serialized from `T`.
///
/// As a handler argument, `Json` reads the request body, so it must be the handler's last
/// argument:
///
/// ```no_run
/// use laravel::http::Json;
/// # #[derive(serde::Deserialize, serde::Serialize, laravel::validation::Validate)] struct Post { title: String }
///
/// async fn store(Json(post): Json<Post>) -> Json<Post> {
///     // Store the post...
///     Json(post)
/// }
/// ```
///
/// Extraction fails with a `400` when the body isn't valid JSON, and with a `415` when the
/// request's `Content-Type` isn't JSON. A body larger than its
/// [`LimitBody`](crate::http::middleware::LimitBody) fails with a `413`. JSON that doesn't fit `T`
/// fails with an [`InvalidInput`](crate::validation::InvalidInput) error, a `422` that names each
/// wrong field. The error handler renders each of these failures as it renders any other error.
///
/// As a response, a value that can't be serialized, such as a map whose keys aren't strings,
/// becomes a `500` that Laravel reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use = "a response does nothing unless it's returned"]
pub struct Json<T>(pub T);

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match serde_json::to_vec(&self.0) {
            Ok(body) => {
                let mut response = axum::response::Response::new(axum::body::Body::from(body));
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                Response::from_http(response)
            }
            Err(error) => Error::new(StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
        }
    }
}
