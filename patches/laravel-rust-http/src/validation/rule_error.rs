/// The error a custom rule returns: a rejected field, or a check that couldn't run.
///
/// To reject invalid input, return [`RuleError::invalid`] or [`Field::reject`](super::Field::reject).
/// Propagate service and I/O errors with `?`, including [`laravel::Result`](crate::Result) failures
/// from the database or cache. Those errors stop validation and reach the application's error
/// handler with their original status, headers, and location.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct NotReserved;
///
/// impl ValidationRule for NotReserved {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some("admin" | "root") => Err(RuleError::invalid("This username is reserved.")),
///             _ => Ok(()),
///         }
///     }
/// }
/// ```
#[derive(Debug)]
pub enum RuleError {
    /// The field is invalid. The string is the message to show for the field.
    Invalid(String),
    /// The check couldn't run, such as when the database is unavailable.
    Failed(crate::Error),
}

impl RuleError {
    /// Returns an error that rejects the field with `message` as written. Placeholders such as
    /// `:attribute` stay as they are, so use [`Field::reject`](super::Field::reject) to fill them in.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

/// Converts any error that [`laravel::Error`](crate::Error) converts from into
/// [`RuleError::Failed`], so `?` works on I/O errors, `anyhow::Error`, and `laravel::Error`.
impl<E> From<E> for RuleError
where
    crate::Error: From<E>,
{
    #[track_caller]
    fn from(error: E) -> Self {
        Self::Failed(crate::Error::from(error))
    }
}
