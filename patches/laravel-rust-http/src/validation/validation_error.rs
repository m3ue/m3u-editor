use std::fmt;

use super::InvalidInput;

/// The error from validating input: field errors, or a failure that stopped validation.
///
/// [`Request::validate`](crate::http::Request::validate), [`Validate::validate`](super::Validate::validate),
/// and [`Rules::validate`](super::Rules::validate) return this error, so a handler can match the field errors without downcasting. When a handler
/// that returns [`laravel::Result`](crate::Result) propagates it with `?`, the response is the usual
/// validation response for field errors, or the usual error response for a failure.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::validation::{Validate, ValidationError};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Input {
///     #[validate(required)]
///     name: String,
/// }
///
/// async fn store(request: Request) -> laravel::Result<Response> {
///     let input = match request.validate::<Input>().await {
///         Ok(input) => input,
///         Err(ValidationError::Invalid(errors)) => {
///             return Ok(Response::new((
///                 StatusCode::UNPROCESSABLE_ENTITY,
///                 view("users.create", data! { title => "Create a user" })
///                     .with_errors(&errors)
///                     .with_input(&request),
///             )));
///         }
///         Err(ValidationError::Failed(error)) => return Err(error),
///     };
///
///     Ok(Response::new(format!("Hello, {}", input.name)))
/// }
/// ```
#[derive(Debug)]
pub enum ValidationError {
    /// One or more fields failed their rules or didn't decode into the field's type.
    Invalid(InvalidInput),
    /// Validation stopped before it finished. This holds a `403` when `authorize` returns `false`,
    /// or the error of a check that couldn't run, such as when the database is unavailable.
    Failed(crate::Error),
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(errors) => errors.fmt(f),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

impl From<ValidationError> for crate::Error {
    #[track_caller]
    fn from(error: ValidationError) -> Self {
        match error {
            ValidationError::Invalid(errors) => errors.into(),
            ValidationError::Failed(error) => error,
        }
    }
}
