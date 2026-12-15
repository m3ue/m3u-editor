use std::fmt;
use std::sync::{Mutex, PoisonError};

use axum::response::{IntoResponse, Response};
use http::StatusCode;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::context::Internals;
use crate::error::Error;
use crate::errors::Status;
use crate::http::input::{InputObject, InputValue};
use crate::http::{Redirect, Request};

// Validation and typed decoding stop at this many failed fields or bytes of keys and messages...
// Otherwise a huge list of bad items, or a long key over many bad items, makes the errors and...
// response many times larger than the input...
pub(crate) const MAX_FAILED_FIELDS: usize = 1_000;
pub(crate) const MAX_ERROR_BYTES: usize = 256 * 1024;

/// Field errors for invalid input, with messages keyed by field path, such as `user.email`.
///
/// As a response, `InvalidInput` is a `422 Unprocessable Content`. A JSON request receives this
/// body:
///
/// ```json
/// { "message": "The email field is required.", "errors": { "email": ["The email field is required."] } }
/// ```
///
/// A browser request with a session gets a redirect back with the errors and old input instead,
/// no matter which code created the `InvalidInput`. [`Request::parse`](crate::http::Request::parse)
/// returns an `InvalidInput` that names each field that doesn't fit the type, and
/// [`Request::validate`](crate::http::Request::validate) adds the errors from the declared rules.
/// Serializing an `InvalidInput` writes only the messages, keyed by field.
///
/// ```
/// use laravel::validation::InvalidInput;
///
/// let errors = InvalidInput::new().with("email", "This email address is already taken.");
/// assert_eq!(errors.errors()["email"], ["This email address is already taken."]);
/// ```
///
/// A page with several forms uses [`for_form`](Self::for_form) to show each form's errors next to
/// that form. Errors without a form name belong to the `default` form. When a handler returns them
/// after validating a type with `#[validate(form = "..")]`, such as with [`invalid!`], they belong
/// to that type's form instead, like the rule errors from the same request.
#[derive(Clone, Default, Serialize, Deserialize, Status)]
#[serde(transparent)]
#[status(422)]
pub struct InvalidInput {
    errors: IndexMap<String, Vec<String>>,
    #[serde(skip)]
    form: Option<String>,
    #[serde(skip)]
    bytes: usize,
}

impl fmt::Debug for InvalidInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvalidInput")
            .field("errors", &self.errors)
            .field("form", &self.form)
            .finish()
    }
}

impl PartialEq for InvalidInput {
    fn eq(&self, other: &Self) -> bool {
        self.errors == other.errors && self.form == other.form
    }
}

impl Eq for InvalidInput {}

impl InvalidInput {
    /// Returns an empty set of errors without a form name.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a message for a field and returns the errors, for building them in one expression. A
    /// field may have several messages.
    #[must_use]
    pub fn with(mut self, field: impl Into<String>, message: impl Into<String>) -> Self {
        self.add(field, message);
        self
    }

    /// Adds a message for a field, after any messages it already has.
    pub fn add(&mut self, field: impl Into<String>, message: impl Into<String>) -> &mut Self {
        let field = field.into();
        let message = message.into();
        let message_len = message.len();
        match self.errors.entry(field) {
            indexmap::map::Entry::Occupied(mut entry) => {
                self.bytes = self.bytes.saturating_add(message_len);
                entry.get_mut().push(message);
            }
            indexmap::map::Entry::Vacant(entry) => {
                self.bytes = self.bytes.saturating_add(entry.key().len()).saturating_add(message_len);
                entry.insert(vec![message]);
            }
        }
        self
    }

    /// Returns the messages by field, in the order they were added.
    #[must_use]
    pub const fn errors(&self) -> &IndexMap<String, Vec<String>> {
        &self.errors
    }

    /// Returns whether no field has a message.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    /// Whether as many fields or error bytes have accumulated as validation and typed decoding report.
    pub(crate) fn is_full(&self) -> bool {
        self.errors.len() >= MAX_FAILED_FIELDS || self.bytes >= MAX_ERROR_BYTES
    }

    /// Names the form the errors belong to, for a page with several forms.
    ///
    /// Views read a named form's errors with `error("email", form="login")`. An explicit name
    /// takes precedence over the request's `_form` field and the validated type's name. JSON
    /// responses don't include the form's name.
    ///
    /// ```
    /// use laravel::validation::InvalidInput;
    ///
    /// let errors = InvalidInput::new()
    ///     .with("email", "These credentials do not match our records.")
    ///     .for_form("login");
    ///
    /// assert_eq!(errors.form(), "login");
    /// ```
    #[must_use]
    pub fn for_form(mut self, form: impl Into<String>) -> Self {
        self.form = Some(form.into());
        self
    }

    /// Returns the name of the form the errors belong to. It's `default` unless
    /// [`for_form`](Self::for_form) named another form.
    #[must_use]
    pub fn form(&self) -> &str {
        self.form.as_deref().unwrap_or("default")
    }

    /// The explicit form, the form submitted with the request, or the validated type's form.
    pub(crate) fn page_form(&self) -> String {
        if let Some(form) = &self.form {
            return form.clone();
        }

        let input = crate::context::Context::current().and_then(|context| context.request()?.form_input());
        input
            .as_deref()
            .and_then(submitted_form_json)
            .unwrap_or_else(|| validated_form().unwrap_or("default"))
            .to_owned()
    }
}

/// Writes the first message and the number of remaining messages, such as
/// "The name field is required. (and 1 more error)", or "The given data was invalid." when there
/// are no messages.
impl fmt::Display for InvalidInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut messages = self.errors.values().flatten();
        let Some(first) = messages.next() else {
            return f.write_str("The given data was invalid.");
        };

        f.write_str(first)?;
        match messages.count() {
            0 => Ok(()),
            1 => f.write_str(" (and 1 more error)"),
            more => write!(f, " (and {more} more errors)"),
        }
    }
}

impl std::error::Error for InvalidInput {}

/// The built-in rendering of invalid input: JSON with the field messages, or a redirect back with
/// the errors and old input for a browser form that has a session.
pub(crate) fn render(error: &Error, request: &Request, status: StatusCode) -> Option<Response> {
    let invalid = error.downcast_ref::<InvalidInput>()?;
    if status.is_server_error() {
        return None;
    }

    if request.expects_json() {
        let body = json!({ "message": error.to_string(), "errors": invalid });
        return Some((status, axum::Json(body)).into_response());
    }
    if status != StatusCode::UNPROCESSABLE_ENTITY || request.session().is_err() {
        return None;
    }

    let input = crate::context::Context::current()
        .and_then(|context| context.request()?.form_input())
        .unwrap_or_else(|| request.form_input());
    let redirect = Redirect::back().with_errors(invalid).with_input_map(&input);
    Some(crate::http::IntoResponse::into_response(redirect).into_http())
}

pub(super) fn submitted_form(input: &InputObject) -> Option<&str> {
    input
        .get("_form")
        .and_then(InputValue::as_str)
        .filter(|form| !form.is_empty())
}

fn submitted_form_json(input: &Map<String, Value>) -> Option<&str> {
    input
        .get("_form")
        .and_then(Value::as_str)
        .filter(|form| !form.is_empty())
}

/// The form of the type that the current request validated last, such as `plan` for a handler that
/// took a `Valid<UpdatePlan>` with `#[validate(form = "plan")]`.
#[derive(Default)]
pub(crate) struct ValidatedForm(Mutex<Option<&'static str>>);

impl ValidatedForm {
    pub(crate) fn set(form: &'static str) {
        let Some(context) = crate::context::Context::current() else {
            return;
        };
        if let Some(request) = context.request() {
            *request.local::<Self>().0.lock().unwrap_or_else(PoisonError::into_inner) = Some(form);
        }
    }
}

fn validated_form() -> Option<&'static str> {
    let form = crate::context::Context::current()?.request()?.local::<ValidatedForm>();
    *form.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns an [`InvalidInput`] error from the current function, built from `field => message` pairs.
///
/// The macro expands to `return Err(errors.into())`, so the function's error type must convert
/// from `InvalidInput`, as [`laravel::Error`](crate::Error) does. When the handler validated a type
/// that names its form, such as with `#[validate(form = "plan")]`, the errors belong to that form.
///
/// Write each field as a name, a quoted path such as `"items.0.quantity"`, or a string expression
/// such as `format!("items.{index}.quantity")`. To give a field several messages, pass a list of
/// messages or repeat the field. The messages keep their order.
///
/// ```
/// use laravel::validation::invalid;
///
/// fn check(taken: bool, index: usize) -> laravel::Result<()> {
///     if taken {
///         invalid!(
///             email => "This email address is already taken.",
///             password => ["The password is too common.", "The password appeared in a data breach."],
///             format!("items.{index}.quantity") => "Only 3 are left in stock.",
///         );
///     }
///
///     Ok(())
/// }
///
/// let error = check(true, 0).unwrap_err();
/// let errors = error
///     .downcast_ref::<laravel::validation::InvalidInput>()
///     .unwrap()
///     .errors();
///
/// assert_eq!(errors["password"].len(), 2);
/// assert_eq!(errors["items.0.quantity"], ["Only 3 are left in stock."]);
/// ```
///
/// To check several conditions before you decide, collect the errors in an [`InvalidInput`] with
/// [`add`](InvalidInput::add), and return it when it isn't empty.
#[macro_export]
#[doc(hidden)]
macro_rules! __invalid {
    (@add $errors:ident;) => {};
    (@add $errors:ident; $field:ident => [$($message:expr),+ $(,)?] $(, $($rest:tt)*)?) => {
        $( $errors.add($crate::view::__private::name(::std::stringify!($field)), $message); )+
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:literal => [$($message:expr),+ $(,)?] $(, $($rest:tt)*)?) => {
        $( $errors.add($field, $message); )+
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:expr => [$($message:expr),+ $(,)?] $(, $($rest:tt)*)?) => {
        {
            let field: ::std::string::String = ::core::convert::Into::into($field);
            $( $errors.add(field.as_str(), $message); )+
        }
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:ident => $message:expr $(, $($rest:tt)*)?) => {
        $errors.add($crate::view::__private::name(::std::stringify!($field)), $message);
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:literal => $message:expr $(, $($rest:tt)*)?) => {
        $errors.add($field, $message);
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:expr => $message:expr $(, $($rest:tt)*)?) => {
        $errors.add($field, $message);
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $($unexpected:tt)+) => {
        ::core::compile_error!(
            "invalid `invalid!` syntax; expected `field => \"message\"` or `field => [\"message\", ...]`"
        );
    };
    ($($fields:tt)+) => {{
        let mut errors = $crate::validation::InvalidInput::new();
        $crate::__invalid!(@add errors; $($fields)+);
        return ::core::result::Result::Err(::core::convert::Into::into(errors));
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_show_the_first_message_and_count_the_rest() {
        let mut input = InvalidInput::new();
        assert_eq!(input.to_string(), "The given data was invalid.");
        input.add("name", "The name field is required.");
        assert_eq!(input.to_string(), "The name field is required.");
        input.add("email", "The email field is required.");
        assert_eq!(input.to_string(), "The name field is required. (and 1 more error)");
        input.add("email", "The email must be valid.");
        assert_eq!(input.to_string(), "The name field is required. (and 2 more errors)");
    }

    #[test]
    fn invalid_macro_accepts_computed_field_expressions() {
        fn check(index: usize, key: &str) -> Result<(), InvalidInput> {
            crate::__invalid!(
                email => "Taken.",
                format!("members.{index}.user_id") => "Already a member.",
                format!("items.{index}.qty") => ["Too few.", "Must be even."],
                (key) => "Reserved.",
                "plain.key" => "Invalid.",
            );
        }

        let err = check(2, "custom.path").unwrap_err();
        assert_eq!(err.errors()["email"], ["Taken."]);
        assert_eq!(err.errors()["members.2.user_id"], ["Already a member."]);
        assert_eq!(err.errors()["items.2.qty"], ["Too few.", "Must be even."]);
        assert_eq!(err.errors()["custom.path"], ["Reserved."]);
        assert_eq!(err.errors()["plain.key"], ["Invalid."]);
    }
}
