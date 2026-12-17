//! Middleware that normalize string input before handlers read it.

use std::fmt;
use std::sync::Arc;

use crate::error::Result;
use crate::http::input::{InputValue, PASSWORD_FIELDS, Transform, Transforms};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};
use crate::str::Str;

/// Trims leading and trailing whitespace and NUL bytes from string input, except passwords and the
/// fields you name. Validation skips most rules on a string of only those characters, as Laravel
/// does, so trimming them keeps such a string from reaching a handler unchecked.
///
/// `TrimStrings` is in the default global middleware. It trims the input when the handler reads
/// it, including strings inside arrays and nested objects, and it never reads the body only to
/// trim it.
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::TrimStrings;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(TrimStrings::except(["signature"]));
/// }
/// ```
#[derive(Clone)]
pub struct TrimStrings {
    except: Arc<[String]>,
    transform: Transform,
}

impl fmt::Debug for TrimStrings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrimStrings").field("except", &self.except).finish()
    }
}

impl TrimStrings {
    /// Trim every field except these, named by dot-notation path, such as `address.line_1`. A `*`
    /// matches any characters, so `*.sku` names the `sku` of every item in a JSON list body.
    ///
    /// The top-level `password`, `password_confirmation`, and `current_password` fields are
    /// always left untrimmed as well.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let except: Arc<[String]> = PASSWORD_FIELDS
            .into_iter()
            .map(str::to_owned)
            .chain(fields.into_iter().map(Into::into))
            .collect();
        let transform = build_trim_transform(Arc::clone(&except));
        Self { except, transform }
    }

    pub(crate) fn apply_to_http(&self, request: &mut axum::extract::Request, can_skip_empty: bool) {
        defer_transform(&self.transform, request, can_skip_empty);
    }
}

/// Add the transform for whenever the input is read. When every middleware in its chain is built in
/// (`can_skip_empty`), a request without a query string, body, or loaded input has no input to
/// transform, so it gets none.
fn defer_transform(transform: &Transform, request: &mut axum::extract::Request, can_skip_empty: bool) {
    if can_skip_empty
        && request.uri().query().is_none()
        && http_body::Body::is_end_stream(request.body())
        && !crate::http::request::has_loaded_input(request.extensions())
    {
        return;
    }
    request
        .extensions_mut()
        .get_or_insert_default::<Transforms>()
        .push(transform.clone());
}

fn build_trim_transform(except: Arc<[String]>) -> Transform {
    Transform::Strings(Arc::new(move |path, value| {
        value.trim_in_place(
            || !except.iter().any(|field| path.resembles(field)),
            |string| string.trim_matches(|c: char| c.is_whitespace() || c == '\0'),
        );
    }))
}

impl Default for TrimStrings {
    /// Trim every field except the top-level password fields.
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for TrimStrings {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.add_transform(self.transform.clone());
        Ok(next.run(request).await)
    }
}

/// Turns empty string input into `null`, except the fields you name.
///
/// `ConvertEmptyStringsToNull` is in the default global middleware, after [`TrimStrings`], so a
/// field that holds only whitespace also becomes `null`. Like `TrimStrings`, it converts the input
/// when the handler reads it.
#[derive(Clone)]
pub struct ConvertEmptyStringsToNull {
    except: Arc<[String]>,
    transform: Transform,
}

impl fmt::Debug for ConvertEmptyStringsToNull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertEmptyStringsToNull")
            .field("except", &self.except)
            .finish()
    }
}

impl ConvertEmptyStringsToNull {
    /// Convert every field except these, named by dot-notation path, such as `address.line_2`. A `*`
    /// matches any characters, so `*.note` names the `note` of every item in a JSON list body.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let except: Arc<[String]> = fields.into_iter().map(Into::into).collect();
        let transform = build_empty_to_null_transform(Arc::clone(&except));
        Self { except, transform }
    }

    pub(crate) fn apply_to_http(&self, request: &mut axum::extract::Request, can_skip_empty: bool) {
        defer_transform(&self.transform, request, can_skip_empty);
    }
}

fn build_empty_to_null_transform(except: Arc<[String]>) -> Transform {
    Transform::Strings(Arc::new(move |path, value| {
        if value.as_str() == Some("") && !except.iter().any(|field| path.resembles(field)) {
            *value = InputValue::null();
        }
    }))
}

impl Default for ConvertEmptyStringsToNull {
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for ConvertEmptyStringsToNull {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.add_transform(self.transform.clone());
        Ok(next.run(request).await)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn trims_then_converts_except_the_given_fields() {
        let mut input = InputValue::from(json!({
            "name": "  Taylor  ",
            "password": "  secret  ",
            "empty": "   ",
            "tags": [" a ", ""],
            "user": { "bio": " hi " },
        }));

        TrimStrings::default().transform.apply_value(&mut input);
        ConvertEmptyStringsToNull::default().transform.apply_value(&mut input);

        assert_eq!(
            input,
            InputValue::from(json!({
                "name": "Taylor",
                "password": "  secret  ",
                "empty": null,
                "tags": ["a", null],
                "user": { "bio": "hi" },
            }))
        );
    }

    #[test]
    fn fields_given_to_except_are_added_to_the_passwords() {
        let mut input = InputValue::from(json!({ "password": " pw ", "secret": " s ", "name": " n " }));

        TrimStrings::except(["secret"]).transform.apply_value(&mut input);

        assert_eq!(
            input,
            InputValue::from(json!({ "password": " pw ", "secret": " s ", "name": "n" }))
        );
    }

    #[test]
    fn empty_strings_become_null_except_the_given_fields() {
        let mut input = InputValue::from(json!({ "kept": "", "nulled": "" }));

        ConvertEmptyStringsToNull::except(["kept"])
            .transform
            .apply_value(&mut input);

        assert_eq!(input, InputValue::from(json!({ "kept": "", "nulled": null })));
    }

    #[test]
    fn nested_fields_are_excepted_by_their_dot_path() {
        let mut input = InputValue::from(json!({
            "address": { "line_1": " a ", "line_2": " b " },
            "tags": [" x ", " y "],
        }));

        TrimStrings::except(["address.line_2", "tags.1"])
            .transform
            .apply_value(&mut input);

        assert_eq!(
            input,
            InputValue::from(json!({
                "address": { "line_1": "a", "line_2": " b " },
                "tags": ["x", " y "],
            }))
        );
    }
}
