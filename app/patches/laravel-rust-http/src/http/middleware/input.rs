//! Middleware that normalize string input before handlers read it.

use std::fmt::{self, Write as _};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::error::Result;
use crate::http::input::{PASSWORD_FIELDS, Transform, Transforms};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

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
    /// Trim every field except these, named by dot-notation path, such as `address.line_1`.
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
        .push(Arc::clone(transform));
}

fn build_trim_transform(except: Arc<[String]>) -> Transform {
    Arc::new(move |input| {
        each_string(input, &|path, value| {
            if let Value::String(string) = value
                && !except.iter().any(|field| field == path)
            {
                let trimmed = string.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                if trimmed.len() != string.len() {
                    *string = trimmed.to_owned();
                }
            }
        });
    })
}

impl Default for TrimStrings {
    /// Trim every field except the top-level password fields.
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for TrimStrings {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.transform_input_arc(Arc::clone(&self.transform));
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
    /// Convert every field except these, named by dot-notation path, such as `address.line_2`.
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
    Arc::new(move |input| {
        each_string(input, &|path, value| {
            if value.as_str() == Some("") && !except.iter().any(|field| field == path) {
                *value = Value::Null;
            }
        });
    })
}

impl Default for ConvertEmptyStringsToNull {
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for ConvertEmptyStringsToNull {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.transform_input_arc(Arc::clone(&self.transform));
        Ok(next.run(request).await)
    }
}

fn each_string(input: &mut Map<String, Value>, visit: &impl Fn(&str, &mut Value)) {
    let mut path = String::new();
    for (key, value) in input.iter_mut() {
        path.clear();
        path.push_str(key);
        walk(value, &mut path, visit);
    }
}

fn walk(value: &mut Value, path: &mut String, visit: &impl Fn(&str, &mut Value)) {
    let parent = path.len();
    match value {
        Value::String(_) => visit(path, value),
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                let _ = write!(path, ".{index}");
                walk(item, path, visit);
                path.truncate(parent);
            }
        }
        Value::Object(object) => {
            for (key, item) in object.iter_mut() {
                path.push('.');
                path.push_str(key);
                walk(item, path, visit);
                path.truncate(parent);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn trims_then_converts_except_the_given_fields() {
        let Value::Object(mut input) = json!({
            "name": "  Taylor  ",
            "password": "  secret  ",
            "empty": "   ",
            "tags": [" a ", ""],
            "user": { "bio": " hi " },
        }) else {
            unreachable!()
        };

        (TrimStrings::default().transform)(&mut input);
        (ConvertEmptyStringsToNull::default().transform)(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({
                "name": "Taylor",
                "password": "  secret  ",
                "empty": null,
                "tags": ["a", null],
                "user": { "bio": "hi" },
            })
        );
    }

    #[test]
    fn fields_given_to_except_are_added_to_the_passwords() {
        let Value::Object(mut input) = json!({ "password": " pw ", "secret": " s ", "name": " n " }) else {
            unreachable!()
        };

        (TrimStrings::except(["secret"]).transform)(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({ "password": " pw ", "secret": " s ", "name": "n" })
        );
    }

    #[test]
    fn empty_strings_become_null_except_the_given_fields() {
        let Value::Object(mut input) = json!({ "kept": "", "nulled": "" }) else {
            unreachable!()
        };

        (ConvertEmptyStringsToNull::except(["kept"]).transform)(&mut input);

        assert_eq!(Value::Object(input), json!({ "kept": "", "nulled": null }));
    }

    #[test]
    fn nested_fields_are_excepted_by_their_dot_path() {
        let Value::Object(mut input) = json!({
            "address": { "line_1": " a ", "line_2": " b " },
            "tags": [" x ", " y "],
        }) else {
            unreachable!()
        };

        (TrimStrings::except(["address.line_2", "tags.1"]).transform)(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({
                "address": { "line_1": "a", "line_2": " b " },
                "tags": ["x", " y "],
            })
        );
    }
}
