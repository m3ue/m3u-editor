//! The `Cache-Control` header Symfony gives every editor response (but a bare 301 redirect).

use laravel::http::{HeaderValue, Middleware, Next, header};
use laravel::prelude::*;

/// Symfony's `ResponseHeaderBag::computeCacheControlValue()`: `no-cache, private` when a
/// response sets no cache headers, and a response's own directives sorted by name, with
/// `private` added unless it says `public`, `private` or `s-maxage`.
pub(crate) struct SymfonyCacheControl;

impl Middleware for SymfonyCacheControl {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let mut response = next.run(request).await;
        // `Response::prepare()`: an empty (204 or 304) response has no body headers
        if matches!(response.status(), StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED) {
            response.headers_mut().remove(header::CONTENT_TYPE);
            response.headers_mut().remove(header::CONTENT_LENGTH);
        }
        // `RedirectResponse` drops the header from a 301 that didn't set its own
        if response.status() == StatusCode::MOVED_PERMANENTLY && !response.headers().contains_key(header::CACHE_CONTROL)
        {
            return Ok(response);
        }
        let headers = response.headers_mut();
        let value = match headers.get(header::CACHE_CONTROL).and_then(|value| value.to_str().ok()) {
            Some(value) => compute(Some(value), false),
            None => compute(
                None,
                headers.contains_key(header::LAST_MODIFIED) || headers.contains_key(header::EXPIRES),
            ),
        };
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(header::CACHE_CONTROL, value);
        }
        Ok(response)
    }
}

/// The header for a response's own `Cache-Control` (if any).
fn compute(own: Option<&str>, has_validators: bool) -> String {
    let Some(own) = own.filter(|own| !own.trim().is_empty()) else {
        return if has_validators {
            "private, must-revalidate"
        } else {
            "no-cache, private"
        }
        .to_owned();
    };

    // `HeaderUtils::split()` then `combine()`: name => value, later names replacing earlier ones
    let mut directives: Vec<(String, Option<String>)> = Vec::new();
    for part in own.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, value) = match part.split_once('=') {
            Some((name, value)) => (
                name.trim().to_lowercase(),
                Some(value.trim().trim_matches('"').to_owned()),
            ),
            None => (part.to_lowercase(), None),
        };
        directives.retain(|(existing, _)| *existing != name);
        directives.push((name, value));
    }
    directives.sort_by(|left, right| left.0.cmp(&right.0));

    let header = directives
        .iter()
        .map(|(name, value)| match value {
            Some(value) => format!("{name}={value}"),
            None => name.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let has = |name: &str| directives.iter().any(|(existing, _)| existing == name);
    if has("public") || has("private") || has("s-maxage") {
        header
    } else {
        format!("{header}, private")
    }
}

#[cfg(test)]
mod tests {
    use super::compute;

    #[test]
    fn computes_like_symfony() {
        assert_eq!(compute(None, false), "no-cache, private");
        assert_eq!(
            compute(Some("no-cache, must-revalidate"), false),
            "must-revalidate, no-cache, private"
        );
        assert_eq!(
            compute(Some("no-cache, no-store, must-revalidate"), false),
            "must-revalidate, no-cache, no-store, private"
        );
        assert_eq!(compute(Some("public, max-age=3600"), false), "max-age=3600, public");
        assert_eq!(compute(Some("max-age=60"), false), "max-age=60, private");
    }
}
