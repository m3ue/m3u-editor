//! Validation messages on the responses that show them: a redirect back to the form, or the form's view.

use std::borrow::Borrow;

use serde_json::Value;

use super::InvalidInput;
use crate::http::Redirect;
use crate::view::View;

impl Redirect {
    /// Flashes validation messages to the session for the next page, where views and Inertia pages
    /// read them as `errors`. Like [`with`](Self::with), it requires a session.
    ///
    /// The messages are stored under the name of their [form](InvalidInput::for_form). Errors without
    /// an explicit name use the request's `_form` field or the validated type's form, such as `login`
    /// for a handler that took a `Valid<Login>` with `#[validate(form = "login")]`. Calling
    /// this for two different forms flashes both sets of errors. Calling it again for the same form
    /// replaces that form's earlier errors.
    pub fn with_errors(mut self, errors: impl Borrow<InvalidInput>) -> Self {
        let errors = errors.borrow();
        let form = errors.page_form();
        let messages = serde_json::json!(errors.errors());

        if let Some((_, Value::Object(forms))) = self.flash.0.iter_mut().find(|(key, _)| key == "errors") {
            forms.insert(form, messages);
            return self;
        }
        self.with("errors", serde_json::json!({ form: messages }))
    }
}

impl View {
    /// Gives the view a form's field messages as `errors`, in place of the messages the session
    /// flashed. Every view has an `errors` map, which is empty when there are no messages, so a
    /// template can always look up a field's messages.
    ///
    /// Messages for a named [form](crate::validation::InvalidInput::for_form), or for the form of the
    /// type the request validated, go in `form_errors` instead, under the form's name. Templates read them with `error("email", form="login")`.
    ///
    /// ```no_run
    /// # use laravel::http::StatusCode;
    /// # use laravel::validation::InvalidInput;
    /// # use laravel::view::{View, data, view};
    /// # fn check(_: &str) -> Result<(), InvalidInput> { Ok(()) }
    /// async fn store(email: String) -> (StatusCode, View) {
    ///     match check(&email) {
    ///         Ok(()) => (StatusCode::OK, view("signup.done", ())),
    ///         Err(errors) => (
    ///             StatusCode::UNPROCESSABLE_ENTITY,
    ///             view("signup.form", data! { email }).with_errors(errors).fragment("form"),
    ///         ),
    ///     }
    /// }
    /// ```
    pub fn with_errors(mut self, errors: impl Borrow<InvalidInput>) -> Self {
        let errors = errors.borrow();
        let form = errors.page_form();
        if form == "default" {
            self.data.insert("errors", errors.errors());
        }
        self.data
            .insert("form_errors", serde_json::json!({ form: errors.errors() }));
        self
    }
}
