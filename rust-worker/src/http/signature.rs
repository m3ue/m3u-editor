//! Laravel's signed URLs (`ValidateSignature`): the HMAC of the URL with the app key,
//! checked as `hasValidSignatureWhileIgnoring()` does.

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
    let key = laravel::config().app.key.clone().unwrap_or_default();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(original.as_bytes());
    let expected = hex::encode(mac.finalize().into_bytes());
    if expected != signature {
        return false;
    }
    match expires.filter(|expires| crate::playlist::output::m3u::php_truthy(expires)) {
        Some(expires) => crate::support::app_time::instant().as_second() <= crate::support::numbers::int(&expires),
        None => true,
    }
}
