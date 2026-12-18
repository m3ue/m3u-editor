//! The input the application never flashes to the session.

use serde_json::{Map, Value};

use super::ErrorHandler;
use crate::context::{Context, Internals};
use crate::http::input::{PASSWORD_FIELDS, forget};
use crate::http::{Redirect, Request};
use crate::view::View;

impl Redirect {
    /// Flash the request's input as old input, which the next page reads with
    /// [`old`](crate::http::Request::old). Laravel leaves out the top-level `password`,
    /// `password_confirmation`, and `current_password` fields, the fields given to
    /// [`Errors::dont_flash`](super::Errors::dont_flash), and, once the request has been
    /// validated, every [`Password`](crate::hash::Password) field at any depth, with its
    /// confirmation.
    ///
    /// ```no_run
    /// use laravel::http::{Redirect, Request};
    ///
    /// async fn store(request: Request) -> Redirect {
    ///     // A check of your own fails...
    ///
    ///     Redirect::back().with_input(&request)
    /// }
    /// ```
    pub fn with_input(self, request: &Request) -> Self {
        self.with_input_map(request.form_input())
    }

    pub(crate) fn with_input_map(mut self, input: Map<String, Value>) -> Self {
        self.flash.push_value("_old_input", Value::Object(scrub_input(input)));
        self
    }
}

impl View {
    /// Give the view the request's input as old input, so the template's `old(..)` helper reads it
    /// when rendering a form directly (such as a `422` fragment response without a redirect).
    ///
    /// Laravel leaves out uploaded files, the top-level `password`, `password_confirmation`, and
    /// `current_password` fields, the fields given to
    /// [`Errors::dont_flash`](super::Errors::dont_flash), and, once the request has been
    /// validated, every [`Password`](crate::hash::Password) field at any depth, with its
    /// confirmation.
    ///
    /// ```no_run
    /// use laravel::http::{IntoResponse, Request, Response, StatusCode};
    /// use laravel::validation::{Validate, ValidationError};
    /// use laravel::view::{data, view};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// #[validate(anyone)]
    /// struct StorePost {
    ///     #[validate(required)]
    ///     title: String,
    /// }
    ///
    /// async fn store(request: Request) -> laravel::Result<Response> {
    ///     let _form = match request.validate::<StorePost>().await {
    ///         Ok(form) => form,
    ///         Err(ValidationError::Invalid(errors)) => {
    ///             return Ok(view("posts.create", data! {})
    ///                 .with_errors(errors)
    ///                 .with_input(&request)
    ///                 .fragment("form")
    ///                 .into_response()
    ///                 .with_status(StatusCode::UNPROCESSABLE_ENTITY));
    ///         }
    ///         Err(ValidationError::Failed(error)) => return Err(error),
    ///     };
    ///
    ///     Ok(Response::new("saved"))
    /// }
    /// ```
    pub fn with_input(mut self, request: &Request) -> Self {
        self.set_old_input(scrub_input(request.form_input()));
        self
    }
}

fn scrub_input(mut input: Map<String, Value>) -> Map<String, Value> {
    for name in PASSWORD_FIELDS {
        input.remove(name);
    }
    if let Some(context) = Context::current() {
        for path in context.part::<ErrorHandler>().dont_flash() {
            forget(&mut input, path);
        }
    }
    input
}
