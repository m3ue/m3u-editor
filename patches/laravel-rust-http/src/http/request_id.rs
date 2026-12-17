use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::FromRequestParts;
use http::request::Parts;
use http::{HeaderMap, HeaderName, HeaderValue};

/// The header that carries a request ID, both on the request and on the response.
pub const HEADER: &str = "x-request-id";

/// [`HEADER`] as a header name, which looks the header up without parsing its name.
pub const HEADER_NAME: HeaderName = HeaderName::from_static(HEADER);

/// The ID of a request. Every log line written while handling the request carries the ID, and the
/// response returns it in the `X-Request-Id` header. A user who reports a failed request can give
/// you the ID, and you can use it to find the request's logs.
///
/// A request that arrives with an `X-Request-Id` header, such as one set by a load balancer, keeps
/// that ID, so the same ID follows the request through every service. The incoming ID must be 1 to
/// 128 ASCII letters, digits, `-`, `_`, `.`, or `:`. Otherwise, the request gets a new ID of 32 hex
/// digits. You may take a `RequestId` as a handler argument, or read the ID with
/// [`Request::id`](crate::http::Request::id).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(HeaderValue);

impl RequestId {
    #[doc(hidden)]
    pub fn of(headers: &HeaderMap) -> Self {
        if let Some(value) = headers.get(HEADER_NAME)
            && value.to_str().is_ok_and(is_reasonable)
        {
            return Self(value.clone());
        }
        Self::generate()
    }

    fn generate() -> Self {
        let mut bytes = [0_u8; 16];

        if getrandom::fill(&mut bytes).is_err() {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            bytes = nanos.to_be_bytes();
        }

        let mut hex = [0_u8; 32];
        hex::encode_to_slice(bytes, &mut hex).expect("32 hex digits encode 16 bytes");
        Self(HeaderValue::from_bytes(&hex).expect("hex digits are visible ASCII"))
    }

    /// The ID as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.to_str().expect("request IDs are ASCII")
    }
}

/// Framework-only accessors on [`RequestId`], kept off its public API.
pub trait RequestIdInternals {
    fn as_header_value(&self) -> HeaderValue;
    fn into_header_value(self) -> HeaderValue;
}

impl RequestIdInternals for RequestId {
    fn as_header_value(&self) -> HeaderValue {
        self.0.clone()
    }

    fn into_header_value(self) -> HeaderValue {
        self.0
    }
}

/// Whether a client's ID is safe to keep. The logs include the ID, so it's accepted only when it
/// can't forge a log line. It must be 1 to 128 characters long and use only ASCII letters, digits,
/// `-`, `_`, `.`, and `:`.
fn is_reasonable(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestId {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(id) = parts.extensions.get::<Self>() {
            return Ok(id.clone());
        }
        if let Some(id) = crate::context::Context::current()
            .and_then(|context| crate::context::Internals::request(&context)?.id_header())
        {
            return Ok(Self(id));
        }
        Ok(Self::of(&parts.headers))
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn headers(id: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(HEADER, HeaderValue::from_str(id).unwrap());
        headers
    }

    #[test]
    fn new_ids_are_unique() {
        assert_ne!(RequestId::of(&HeaderMap::new()), RequestId::of(&HeaderMap::new()));
    }

    #[test]
    fn ids_that_could_forge_log_lines_are_replaced() {
        assert_ne!(RequestId::of(&headers("1 INFO forged")).as_str(), "1 INFO forged");
    }
}
