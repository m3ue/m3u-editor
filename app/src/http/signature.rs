//! Laravel's signed URLs (`ValidateSignature`): the HMAC of the URL with the app key,
//! checked as `hasValidSignatureWhileIgnoring()` does: with the app key or any of the
//! previous keys (`APP_PREVIOUS_KEYS`).

use hmac::{Hmac, KeyInit, Mac};
use laravel::prelude::*;
use sha2::Sha256;

/// `ValidateSignature::relative($ignore)`: the raw path and query (without `signature` and
/// the ignored parameters) signed with the app key, and any `expires` not passed.
pub(crate) fn valid_relative(request: &Request, ignore: &[&str]) -> bool {
    let query = request.uri().query().unwrap_or("");
    let mut signature = None;
    let mut expires = None;
    for parameter in query.split('&') {
        let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
        match name {
            "signature" => signature = Some(super::input::urldecode(value)),
            "expires" => expires = Some(super::input::urldecode(value)),
            _ => {}
        }
    }
    let Some(signature) = signature else {
        return false;
    };
    let kept = query
        .split('&')
        .filter(|parameter| {
            let name = parameter.split_once('=').map_or(*parameter, |(name, _)| name);
            name != "signature" && !ignore.contains(&name)
        })
        .collect::<Vec<_>>()
        .join("&");
    // `'/'.$request->path()`: the path without its outer slashes
    let path = request.uri().path().trim_matches('/');
    let original = format!("/{path}?{kept}");
    let original = original.trim_end_matches('?');
    let keys =
        std::iter::once(laravel::config().app.key.clone().unwrap_or_default()).chain(crate::config::previous_keys());
    if !signed_by_any(original, &signature, keys) {
        return false;
    }
    match expires.filter(|expires| crate::playlist::output::m3u::php_truthy(expires)) {
        Some(expires) => crate::support::app_time::instant().as_second() <= crate::support::numbers::int(&expires),
        None => true,
    }
}

/// `hasCorrectSignature()`: whether any of the keys (the current one first, then each previous
/// one) signed the URL.
fn signed_by_any(original: &str, signature: &str, keys: impl IntoIterator<Item = String>) -> bool {
    keys.into_iter().any(|key| {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
        mac.update(original.as_bytes());
        hex::encode(mac.finalize().into_bytes()) == signature
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(original: &str, key: &str) -> String {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
        mac.update(original.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn a_previous_key_still_verifies_what_it_signed() {
        let url = "/dvr/signed/abc?expires=1";
        let old = sign(url, "base64:old");
        let keys = || ["base64:new".to_owned(), "base64:old".to_owned()];
        assert!(signed_by_any(url, &sign(url, "base64:new"), keys()));
        assert!(signed_by_any(url, &old, keys()));
        assert!(!signed_by_any(url, &old, ["base64:new".to_owned()]));
        assert!(!signed_by_any(url, &sign(url, "base64:other"), keys()));
    }
}
