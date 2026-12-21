use http::StatusCode;
use serde::de::DeserializeOwned;

use super::decoded::{Decoded, ProjectContext, ValidationMode};
use super::invalid_input::submitted_form;
use super::{FromInput, QueryInput, ValidatesRequest, ValidationError, strip_failed_lenient, typed};
use crate::error::{Error, Result};
use crate::http::input::{InputObject, descend_input};
use crate::http::request::{BodyKind, JsonBody};
use crate::http::{Json, Request};
use axum::body::Body;
use axum::extract::FromRequest;

impl Request {
    /// Returns the JSON body deserialized into a type, whatever its shape: an object, a list such
    /// as a batch of items, or a single value. Request input holds only objects, so a handler
    /// reads a list or a single value with this method. The type must implement [`FromInput`].
    ///
    /// ```no_run
    /// # #[derive(serde::Deserialize, laravel::validation::Validate)] struct Item { sku: String }
    /// async fn import(request: laravel::http::Request) -> laravel::Result<String> {
    ///     let items: Vec<Item> = request.json()?;
    ///     Ok(format!("{} items", items.len()))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `400` error when the body isn't JSON or is a multipart form, and a `413` error
    /// when a JSON body's keys (each counted with its parent keys) exceed ten times the route's
    /// [`LimitBody`](crate::http::middleware::LimitBody). Like [`parse`](Self::parse), returns a
    /// `422` error that names the field when the body doesn't fit the type. In middleware that
    /// hasn't read the body with [`load_input`](Self::load_input), returns a `500` error.
    pub fn json<T: FromInput>(&self) -> Result<T> {
        let body = self.json_body()?;
        let (decoded, passwords) = match &body {
            JsonBody::Object(object) => {
                let (decoded, passwords) = typed::deserialize_input_passwords::<T>(object);
                (decoded, expand_password_confirmations(object, passwords))
            }
            JsonBody::Value(value) => {
                let (decoded, passwords) = typed::deserialize_passwords::<T>(value);
                let passwords = match value.as_object() {
                    Some(object) => expand_password_confirmations(object, passwords),
                    None => passwords,
                };
                (decoded, passwords)
            }
        };
        drop(body);
        self.hide_passwords(passwords);
        let mut value = decoded.map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))?;
        value.transform();
        Ok(value)
    }

    /// Decodes and validates the request's input with the rules declared on `T`.
    ///
    /// First, `T`'s [`authorize`](ValidatesRequest::authorize) runs. Then the input decodes into
    /// `T`, and `T`'s [`rules`](ValidatesRequest::rules) runs with `&self` to return the rules to
    /// validate against the decoded value. When a field doesn't decode, only the declared rules
    /// check the other fields. The error lists both decoding errors and rule
    /// errors together, even when one field's error prevents the type from being constructed.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when fields don't pass. As a response, that error is a
    /// `422` for JSON and API requests. A browser request with a session gets a redirect back with
    /// the errors and old input, without passwords.
    ///
    /// Returns [`ValidationError::Failed`] with a `403` when `authorize` returns `false`. It also
    /// returns `Failed` with the error of `authorize`, `rules`, or an async rule that couldn't run.
    /// Match `Invalid` to render the form yourself, or propagate the error with `?` for the
    /// standard responses.
    ///
    /// ```no_run
    /// # async fn store(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// #[validate(anyone)]
    /// struct StorePost {
    ///     #[validate(bail, required, max_length(255))]
    ///     title: String,
    /// }
    ///
    /// let post: StorePost = request.validate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate<T: DeserializeOwned + ValidatesRequest + Send>(
        &self,
    ) -> impl std::future::Future<Output = Result<T, ValidationError>> + Send + '_ {
        let input = self.input_tree();
        async move {
            let (value, errors) = self.check_input::<T>(input, None).await?;
            match value {
                Some(value) if errors.is_empty() => {
                    super::invalid_input::ValidatedForm::set(T::form());
                    Ok(value)
                }
                _ => Err(ValidationError::Invalid(
                    errors.for_form(submitted_form(input).unwrap_or(T::form())),
                )),
            }
        }
    }

    pub(super) async fn validate_precognition<T: DeserializeOwned + ValidatesRequest + Send>(&self) -> Result<()> {
        let errors = self.precognition_errors::<T>().await?;
        if errors.is_empty() { Ok(()) } else { Err(errors.into()) }
    }

    /// Checks the input against `T`'s rules as a live validation request does (only the fields
    /// a `Precognition-Validate-Only` header names, if it names any), and returns the errors
    /// rather than answering. An extractor that validates several inputs checks each this way
    /// and answers once with all their errors, where [`Valid`](super::Valid) answers with the
    /// first input's.
    ///
    /// # Errors
    ///
    /// Returns an error when the header is malformed, the request isn't authorized, or a rule
    /// can't run.
    pub async fn precognition_errors<T: DeserializeOwned + ValidatesRequest + Send>(
        &self,
    ) -> Result<super::InvalidInput> {
        let only = self
            .headers()
            .get("precognition-validate-only")
            .map(|header| {
                header
                    .to_str()
                    .map(super::ValidateOnly::new)
                    .map_err(|_| crate::abort_with(400, "Invalid Precognition-Validate-Only header."))
            })
            .transpose()?;
        let input = self.input_tree();
        let (_, errors) = self.check_input::<T>(input, only).await?;
        Ok(errors.for_form(submitted_form(input).unwrap_or(T::form())))
    }

    async fn check_input<T: DeserializeOwned + ValidatesRequest + Send>(
        &self,
        input: &InputObject,
        only: Option<super::ValidateOnly>,
    ) -> Result<(Option<T>, super::InvalidInput), ValidationError> {
        let declared = T::declared_rules();
        self.hide_passwords(declared.password_paths(input));
        if !T::authorize(self).await.map_err(ValidationError::Failed)? {
            return Err(ValidationError::Failed(crate::abort_with(
                403,
                "This action is unauthorized.",
            )));
        }

        let mut outcome = typed::decode_for_validation::<T>(input);
        self.hide_passwords(expand_password_confirmations(input, outcome.passwords));
        let validation = match &mut outcome.value {
            Some(decoded) => {
                decoded.transform();
                // A partial check still needs the selected fields' rules while the user is...
                // filling in other fields. A full submission already fails on any decode error...
                let rules = if outcome.errors.is_empty() || only.is_some() {
                    decoded.rules(self, declared).await.map_err(ValidationError::Failed)?
                } else {
                    if let Ok(rules) = decoded.rules(self, T::declared_rules()).await {
                        self.hide_passwords(rules.password_paths(input));
                    }
                    declared
                };
                self.hide_passwords(rules.password_paths(input));
                let tree = decoded.__project_root(input, &ProjectContext::new(rules.has_confirmed()));
                rules
                    .validate_decoded(
                        &tree,
                        input,
                        &outcome.failed_paths,
                        Some(self),
                        ValidationMode::Request,
                        only,
                    )
                    .await
            }
            None => {
                declared
                    .validate_decoded(
                        &Decoded::Missing,
                        input,
                        &outcome.failed_paths,
                        Some(self),
                        ValidationMode::Request,
                        only,
                    )
                    .await
            }
        };
        let mut validation = validation.map_err(ValidationError::Failed)?;

        let decode_failed = !outcome.errors.is_empty();
        validation.merge_decode_errors(outcome.errors);
        for conflict in self.conflicts() {
            validation.reject(conflict);
        }

        let value = outcome.value.filter(|_| !decode_failed && validation.only.is_none());
        Ok((value, validation.errors))
    }

    /// Deserializes all of the request's non-file input into a type that implements [`FromInput`],
    /// such as a struct marked with `#[laravel::input]`.
    ///
    /// Forms send every value as text, so numbers and booleans are parsed from the text. For
    /// example, `age=42` reads as a `u32`, and a checked checkbox's `on` reads as `true`.
    ///
    /// Nested fields such as `address[city]` or `items[0][sku]` deserialize into nested structs
    /// and lists. A list holds its entries in index order, even when the form sends `items[1]`
    /// before `items[0]`. A `null` field counts as missing unless its type is an `Option`.
    ///
    /// # Errors
    ///
    /// Returns an [`InvalidInput`] error, a `422 Unprocessable Content`, that names each field
    /// that doesn't match the type. For example, a missing `email` field gets the message "The
    /// email field is required." The error stops after 1,000 failed fields or 256 KB of error keys
    /// and messages (always keeping at least the first error). For input of more than about a
    /// thousand values, it names only the first missing fields.
    pub fn parse<T: FromInput>(&self) -> Result<T> {
        let owned;
        let input = if self.has_files() {
            owned = self.non_file_input();
            &owned
        } else {
            self.input_tree()
        };
        let (decoded, passwords) = typed::deserialize_input_passwords::<T>(input);
        self.hide_passwords(expand_password_confirmations(input, passwords));
        let mut value = decoded.map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))?;
        value.transform();
        Ok(value)
    }

    /// Deserializes and validates the query string alone into a [`QueryInput`] type, ignoring the
    /// body, so a body field can't stand in for a query parameter. Values are parsed from text as
    /// [`parse`](Self::parse) parses them, and input middleware such as `TrimStrings` and
    /// `ConvertEmptyStringsToNull` apply.
    ///
    /// Mark the struct with `#[laravel::query]`. Fields with a fallback (`Option<T>`,
    /// `#[default]`, `#[default = expr]`, or `#[serde(default)]`) are lenient: missing, blank
    /// (`?q=`), or invalid (`?page=abc`) values fall back to `None` or their default. Fields
    /// without a fallback are required.
    ///
    /// ```no_run
    /// # async fn index(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[laravel::query]
    /// struct Search {
    ///     #[default]
    ///     q: String,
    ///     #[default = 1]
    ///     page: u32,
    /// }
    ///
    /// let search: Search = request.query().await?;
    /// # let _ = (search.q, search.page);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `400 Bad Request` wrapping an [`InvalidInput`] when a required parameter (one
    /// without `Option` or a default) is missing, blank, or invalid, or when so many fields fail
    /// that validation stops early. API clients receive a `400` JSON response with the field
    /// errors, and browsers receive a `400` error page rather than a redirect. Any operational
    /// failure from an async validation rule (such as a database outage) is returned with its
    /// original error.
    pub async fn query<T: DeserializeOwned + QueryInput + Send>(&self) -> Result<T> {
        let input = self.query_input();
        let rules = T::declared_rules();
        let lenient = T::__lenient();
        let has_confirmed = rules.has_confirmed();
        self.hide_passwords(rules.password_paths(&input));

        let mut current = input.clone();
        loop {
            let mut outcome = typed::decode_for_validation::<T>(&current);
            self.hide_passwords(expand_password_confirmations(&input, outcome.passwords));
            if let Some(decoded) = outcome.value.as_mut() {
                decoded.transform();
            }

            if !outcome.errors.is_empty()
                && strip_failed_lenient(
                    &mut current,
                    &rules,
                    lenient,
                    outcome.errors.iter().map(typed::DecodeError::key),
                )
            {
                continue;
            }

            let mut validation = {
                let tree = outcome.value.as_ref().map_or(Decoded::Missing, |decoded| {
                    decoded.__project_root(&current, &ProjectContext::new(has_confirmed))
                });
                rules
                    .validate_decoded(
                        &tree,
                        &current,
                        &outcome.failed_paths,
                        Some(self),
                        ValidationMode::Query,
                        None,
                    )
                    .await?
            };

            if validation.errors.is_full() {
                return Err(Error::new(StatusCode::BAD_REQUEST, validation.errors));
            }
            if strip_failed_lenient(&mut current, &rules, lenient, validation.errors.errors().keys()) {
                continue;
            }

            let decode_failed = !outcome.errors.is_empty();
            validation.merge_decode_errors(outcome.errors);

            return match outcome.value {
                Some(value) if !decode_failed && validation.errors.is_empty() => Ok(value),
                _ => Err(Error::new(StatusCode::BAD_REQUEST, validation.errors)),
            };
        }
    }
}

fn expand_password_confirmations(input: &InputObject, paths: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut expanded = Vec::with_capacity(paths.len());
    for path in paths {
        for index in 0..path.len().saturating_sub(1) {
            let Some(parent) = object_at_segments(input, &path[..index]) else {
                break;
            };
            let confirmation = format!("{}_confirmation", path[index]);
            let Some(confirm_value) = parent.get(&confirmation) else {
                continue;
            };
            let mut confirm_path = path[..index].to_vec();
            confirm_path.push(confirmation);
            let rest = &path[index + 1..];
            if descend_input(confirm_value, rest.iter().map(String::as_str)).is_some() {
                confirm_path.extend_from_slice(rest);
            }
            expanded.push(confirm_path);
        }
        expanded.push(path);
    }
    expanded
}

fn object_at_segments<'a>(input: &'a InputObject, segments: &[String]) -> Option<&'a InputObject> {
    let Some((first, rest)) = segments.split_first() else {
        return Some(input);
    };
    descend_input(input.get(first)?, rest.iter().map(String::as_str))?.as_object()
}

impl<S: Send + Sync, T: FromInput> FromRequest<S> for Json<T> {
    type Rejection = Error;

    async fn from_request(request: http::Request<Body>, _state: &S) -> Result<Self> {
        let mut request = Request::from_http(request);
        if request.body_kind() != BodyKind::Json {
            return Err(crate::abort_with(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The request body must be JSON, with a `Content-Type` of `application/json`.",
            ));
        }

        request.load_input().await?;
        request.json().map(Self)
    }
}
