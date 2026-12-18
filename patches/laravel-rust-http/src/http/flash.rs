//! Data a response asks the session to keep for the next request.

use serde::Serialize;
use serde_json::Value;

/// The keys and values that a response flashes. `StartSession` writes them to the session as the response leaves.
#[derive(Debug, Clone, Default)]
pub struct Flash(pub(crate) Vec<(String, Value)>);

impl Flash {
    pub(crate) fn push_value(&mut self, key: impl Into<String>, value: Value) {
        self.0.push((key.into(), value));
    }

    /// Flash a value for the next request, or log an error when it can't be serialized as JSON.
    pub(crate) fn push(&mut self, key: impl Into<String>, value: impl Serialize) {
        let key = key.into();

        match serde_json::to_value(value) {
            Ok(value) => self.0.push((key, value)),
            Err(error) => crate::foundation::telemetry::logging(
                &error,
                || tracing::error!(%error, key, "failed to serialize data flashed with a response"),
            ),
        }
    }
}
