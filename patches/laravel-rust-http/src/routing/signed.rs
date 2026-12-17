use std::fmt::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use super::handler::{HandlerId, RouteHandler};
use super::table::Destination;
use super::url::RouteParams;
use crate::config::app::App;
use crate::context::{Context, Internals};
use crate::crypt::hmac;
use crate::error::Result;
use crate::time::Moment;
use crate::time::MomentInternals as _;

const SIGNATURE: &str = "signature";
const EXPIRES: &str = "expires";

/// The signed absolute URL of the route a handler handles. Laravel builds the URL as
/// [`url::route`](crate::url::route) does, and adds a `signature` query parameter.
///
/// The signature covers the scheme, host, path, and query string, so changing any part of the
/// URL, such as a parameter, invalidates it. Laravel checks a request against the scheme and host
/// it arrived with, as [trusted proxies](crate::http::MiddlewareConfig::trust_proxies) report
/// them.
///
/// Protect the route with [`ValidateSignature`](super::ValidateSignature):
///
/// ```no_run
/// # mod newsletter { pub async fn unsubscribe() {} }
/// # fn handler() -> laravel::Result<()> {
/// // An absolute URL ending in /unsubscribe/1?signature=...
/// let url = laravel::url::signed_route(newsletter::unsubscribe, 1)?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails as [`url::route`](crate::url::route) does. It also fails when there's no `APP_KEY` to
/// sign with, or when a parameter is named `signature` or `expires`.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn signed_route<H, T>(handler: H, parameters: impl RouteParams) -> Result<String>
where
    H: RouteHandler<T>,
{
    sign_route(
        &Context::expect("laravel::url::signed_route()"),
        HandlerId::of(handler),
        parameters,
        None,
        true,
    )
}

/// The signed relative URL (the path and query, without the scheme and host) of the route a
/// handler handles: Laravel's `URL::signedRoute($name, $parameters, absolute: false)`. The
/// signature covers only the path and query, so the URL stays valid on any host the app is
/// reached through. Check it with [`ValidateSignature::relative`](super::ValidateSignature::relative)
/// or [`Request::has_valid_relative_signature`](crate::http::Request::has_valid_relative_signature).
///
/// # Errors
///
/// Fails as [`signed_route`] does.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn signed_relative_route<H, T>(handler: H, parameters: impl RouteParams) -> Result<String>
where
    H: RouteHandler<T>,
{
    sign_route(
        &Context::expect("laravel::url::signed_relative_route()"),
        HandlerId::of(handler),
        parameters,
        None,
        false,
    )
}

/// [`signed_relative_route`] that expires: Laravel's `URL::temporarySignedRoute($name,
/// $expiration, $parameters, absolute: false)`.
///
/// # Errors
///
/// Fails as [`signed_route`] does.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn temporary_signed_relative_route<H, T>(
    handler: H,
    expiration: impl Into<Moment>,
    parameters: impl RouteParams,
) -> Result<String>
where
    H: RouteHandler<T>,
{
    sign_route(
        &Context::expect("laravel::url::temporary_signed_relative_route()"),
        HandlerId::of(handler),
        parameters,
        Some(expiration.into().time()),
        false,
    )
}

/// Signs a path (with any query) as a relative URL, for a URL that isn't built from a route:
/// the path with a `signature` of the path and query.
///
/// # Errors
///
/// Fails when there's no `APP_KEY` to sign with.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn sign_relative(path: &str) -> Result<String> {
    let context = Context::expect("laravel::url::sign_relative()");
    sign_path(&context.config().app, "", path)
}

/// A signed URL, as [`signed_route`] builds it, that stops working at `expiration`. The expiration
/// is either a length of time from now, such as `30.minutes()`, or the [`Moment`] the URL expires
/// at.
///
/// The URL carries the expiration in an `expires` query parameter that the signature covers.
///
/// ```no_run
/// # mod invoices { pub async fn download() {} }
/// use laravel::time::ToSpan;
///
/// # fn handler() -> laravel::Result<()> {
/// let url = laravel::url::temporary_signed_route(invoices::download, 30.minutes(), 1)?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails as [`signed_route`] does.
///
/// # Panics
///
/// Panics outside an application [`Context`](crate::context::Context).
#[track_caller]
pub fn temporary_signed_route<H, T>(
    handler: H,
    expiration: impl Into<Moment>,
    parameters: impl RouteParams,
) -> Result<String>
where
    H: RouteHandler<T>,
{
    temporary_signed_route_to(HandlerId::of(handler), expiration, parameters)
}

/// A [temporary signed URL](temporary_signed_route) for the handler with this ID, for framework
/// code that finds the handler at runtime, such as a page marked `#[laravel::auth::page(..)]`.
#[track_caller]
pub fn temporary_signed_route_to(
    handler: HandlerId,
    expiration: impl Into<Moment>,
    parameters: impl RouteParams,
) -> Result<String> {
    let context = Context::expect("laravel::url::temporary_signed_route()");
    sign_route(&context, handler, parameters, Some(expiration.into().time()), true)
}

fn sign_route(
    context: &Context,
    handler: HandlerId,
    parameters: impl RouteParams,
    expires: Option<SystemTime>,
    absolute: bool,
) -> Result<String> {
    let params = parameters.into_params();

    if let Some((name, _)) = params
        .named
        .iter()
        .find(|(name, _)| [SIGNATURE, EXPIRES].contains(&name.as_str()))
    {
        return Err(crate::error::fail(format!(
            "`{name}` is reserved in signed URLs: give the parameter another name"
        )));
    }

    let Destination { origin, mut path } =
        context
            .part::<crate::routing::RouteTable>()
            .destination(handler, params, context.origin())?;
    if let Some(expires) = expires {
        let separator = if path.contains('?') { '&' } else { '?' };
        let _ = write!(path, "{separator}{EXPIRES}={}", unix_seconds(expires));
    }
    let origin = if absolute { origin.as_str() } else { "" };
    sign_path(&context.config().app, origin, &path)
}

pub fn sign_path(app: &App, origin: &str, path: &str) -> Result<String> {
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(path, query)| (path, Some(query)));

    let key = signing_key(app).ok_or_else(|| {
        crate::error::fail("URLs can't be signed without an `APP_KEY`: run `cargo run -- key:generate`")
    })?;
    let signature = hmac::sign(key, [payload(origin, path, query)]);

    let query = query.map_or_else(String::new, |query| format!("{query}&"));
    let path = format!("{path}?{query}{SIGNATURE}={signature}");

    Ok(Destination {
        origin: origin.to_owned(),
        path,
    }
    .url())
}

/// Check a request's signature by checking its URL, as it arrived, against the application's
/// current and previous keys.
///
/// The query string is checked as it arrived and is never re-encoded, so a URL signed elsewhere
/// validates however it encoded its parameters. `ignore` names parameters that may be added or
/// changed, such as `utm_source`, in addition to the application's `signed_url_ignore` list. That
/// list applies to `has_valid_signature()` too, not only to the middleware.
pub fn verify(
    app: &App,
    origin: &str,
    path: &str,
    query: Option<&str>,
    ignore: &[String],
    now: SystemTime,
) -> std::result::Result<(), InvalidSignature> {
    let mut signatures = Vec::new();
    let mut expires = Vec::new();
    let mut signed = Vec::new();

    for part in query.unwrap_or_default().split('&') {
        let (name, value) = decode(part);

        // Always sign expires so ignored parameters cannot extend a link's lifetime...
        match name.as_str() {
            SIGNATURE => signatures.push(value),
            EXPIRES => {
                expires.push(value);
                signed.push(part);
            }
            name if ignore
                .iter()
                .chain(&app.signed_url_ignore)
                .any(|ignored| ignored == name) => {}
            _ => signed.push(part),
        }
    }

    // Require one signature and at most one expiry to prevent ambiguous parameter interpretation...
    let ([signature], [] | [_]) = (signatures.as_slice(), expires.as_slice()) else {
        return Err(InvalidSignature::Incorrect);
    };

    let signed = signed.join("&");
    let payload = payload(origin, path, Some(&signed));

    if !keys(app).any(|key| hmac::verify(key, [&payload], signature)) {
        return Err(InvalidSignature::Incorrect);
    }

    // Only trust the expiry after verifying its signature...
    match expires.first().map(|expires| expires.parse::<u64>()) {
        None => Ok(()),
        Some(Ok(expires)) if unix_seconds(now) <= expires => Ok(()),
        Some(Ok(_)) => Err(InvalidSignature::Expired),
        Some(Err(_)) => Err(InvalidSignature::Incorrect),
    }
}

/// The signed payload, which is the URL without its signature. The origin is normalized, because
/// hosts aren't case-sensitive and default ports are often left out.
fn payload(origin: &str, path: &str, query: Option<&str>) -> String {
    let origin = origin.to_ascii_lowercase();
    let origin = origin
        .strip_suffix(":80")
        .filter(|origin| origin.starts_with("http://"))
        .or_else(|| {
            origin
                .strip_suffix(":443")
                .filter(|origin| origin.starts_with("https://"))
        })
        .unwrap_or(&origin);

    let url = format!("{origin}{path}");
    let mut payload = url.trim_end_matches('/').to_owned();
    // A relative URL keeps its leading slash, as Laravel's `'/'.$request->path()` does...
    if origin.is_empty() && payload.is_empty() {
        payload.push('/');
    }

    if let Some(query) = query.filter(|query| !query.is_empty()) {
        payload.push('?');
        payload.push_str(query);
    }

    payload
}

/// The key that signs URLs, which is always the current key. Previous keys only check links that
/// were signed before the key was rotated. The key is the raw string, including any `base64:`
/// prefix. A missing or empty key signs nothing.
fn signing_key(app: &App) -> Option<&[u8]> {
    app.key.as_deref().map(str::as_bytes).filter(|key| !key.is_empty())
}

fn keys(app: &App) -> impl Iterator<Item = &[u8]> {
    app.key
        .iter()
        .chain(&app.previous_keys)
        .map(String::as_bytes)
        .filter(|key| !key.is_empty())
}

fn decode(part: &str) -> (String, String) {
    serde_urlencoded::from_str::<Vec<(String, String)>>(part)
        .ok()
        .and_then(|pairs| pairs.into_iter().next())
        .unwrap_or_default()
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Why a request's signature isn't valid. Both variants respond with `403 Forbidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidSignature {
    /// The signature is missing, or it doesn't match the URL because the URL was changed or never
    /// signed.
    #[error("Invalid signature.")]
    Incorrect,
    /// The signature is correct, but the URL has expired.
    #[error("This link has expired.")]
    Expired,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const KEY: &str = "base64:2fl+Ktvkfl+Fuz4Qp/A75G2RTiWVA/ZoKZvp6fiiM10=";

    fn app() -> App {
        App {
            key: Some(KEY.to_owned()),
            ..App::default()
        }
    }

    fn check(url: &str, ignore: &[&str], now: u64) -> std::result::Result<(), InvalidSignature> {
        let uri: http::Uri = url.parse().unwrap();
        let origin = format!("{}://{}", uri.scheme_str().unwrap(), uri.authority().unwrap());
        let ignore: Vec<String> = ignore.iter().map(ToString::to_string).collect();

        verify(
            &app(),
            &origin,
            uri.path(),
            uri.query(),
            &ignore,
            UNIX_EPOCH + Duration::from_secs(now),
        )
    }

    /// A URL signed with HMAC-SHA256 and the raw key string.
    const LARAVEL: &str = "http://localhost/invoices/1?expires=2000000000\
                           &signature=f3721b4dfac03380e99b29a5e9cf416e4d307bfcec9972cfbc5d55bb419cdb7f";

    #[test]
    fn laravel_signatures_validate() {
        assert_eq!(check(LARAVEL, &[], 1_900_000_000), Ok(()));
    }

    #[test]
    fn signs_as_laravel_does() {
        let url = sign_path(&app(), "http://localhost", "/invoices/1?expires=2000000000").unwrap();

        assert_eq!(url, LARAVEL);
    }

    #[test]
    fn relative_signatures_ignore_the_host() {
        let url = sign_path(&app(), "", "/invoices/1?expires=2000000000").unwrap();
        let (path, query) = url.split_once('?').unwrap();

        assert_eq!(verify(&app(), "", path, Some(query), &[], UNIX_EPOCH), Ok(()));
        assert_eq!(
            verify(&app(), "http://localhost", path, Some(query), &[], UNIX_EPOCH),
            Err(InvalidSignature::Incorrect)
        );
        assert_ne!(url, LARAVEL.trim_start_matches("http://localhost"));
    }

    #[test]
    fn relative_signatures_match_laravel() {
        // hash_hmac('sha256', '/invoices/1', KEY)
        let url = sign_path(&app(), "", "/invoices/1").unwrap();
        let signature = url.split_once("signature=").unwrap().1;
        assert!(hmac::verify(KEY.as_bytes(), [b"/invoices/1".as_slice()], signature));
    }

    #[test]
    fn signatures_expire() {
        assert_eq!(check(LARAVEL, &[], 2_000_000_000), Ok(()));
        assert_eq!(check(LARAVEL, &[], 2_000_000_001), Err(InvalidSignature::Expired));
    }

    #[test]
    fn changed_urls_are_incorrect() {
        let changed = [
            LARAVEL.replace("/1?", "/2?"),
            LARAVEL.replace("expires=2000000000", "expires=2100000000"),
            LARAVEL.replace("localhost", "evil.test"),
            LARAVEL.replace("http:", "https:"),
            format!("{LARAVEL}&admin=1"),
            LARAVEL.replace("&signature=f3", "&signature=f4"),
            LARAVEL.split("&signature").next().unwrap().to_owned(),
        ];

        for url in changed {
            assert_eq!(check(&url, &[], 0), Err(InvalidSignature::Incorrect), "{url}");
        }
    }

    #[test]
    fn ignored_parameters_may_be_added() {
        let url = format!("{LARAVEL}&utm_source=newsletter");

        assert_eq!(check(&url, &[], 0), Err(InvalidSignature::Incorrect));
        assert_eq!(check(&url, &["utm_source"], 0), Ok(()));
    }

    #[test]
    fn the_application_may_ignore_parameters_everywhere() {
        let app = App {
            signed_url_ignore: vec!["fbclid".to_owned()],
            ..app()
        };
        let uri: http::Uri = format!("{LARAVEL}&fbclid=abc").parse().unwrap();

        assert_eq!(
            verify(&app, "http://localhost", uri.path(), uri.query(), &[], UNIX_EPOCH),
            Ok(())
        );
    }

    #[test]
    fn expires_cant_be_ignored() {
        let url = LARAVEL.replace("expires=2000000000", "expires=2100000000");

        assert_eq!(check(&url, &["expires"], 0), Err(InvalidSignature::Incorrect));
    }

    #[test]
    fn a_second_signature_or_expiry_is_incorrect() {
        assert_eq!(
            check(&format!("{LARAVEL}&signature=00"), &[], 0),
            Err(InvalidSignature::Incorrect)
        );
        assert_eq!(
            check(&format!("{LARAVEL}&expires=1"), &["expires"], 0),
            Err(InvalidSignature::Incorrect)
        );
    }

    #[test]
    fn hosts_are_compared_without_case_or_default_ports() {
        assert_eq!(check(&LARAVEL.replace("localhost", "LOCALHOST:80"), &[], 0), Ok(()));
    }

    #[test]
    fn previous_keys_validate() {
        let app = App {
            key: Some("base64:a-new-key".to_owned()),
            previous_keys: vec![KEY.to_owned()],
            ..App::default()
        };
        let uri: http::Uri = LARAVEL.parse().unwrap();

        assert_eq!(
            verify(&app, "http://localhost", uri.path(), uri.query(), &[], UNIX_EPOCH),
            Ok(())
        );
    }

    #[test]
    fn only_the_current_key_signs() {
        let retired = App {
            previous_keys: vec![KEY.to_owned()],
            ..App::default()
        };
        let rotated = App {
            key: Some("base64:a-new-key".to_owned()),
            ..retired.clone()
        };

        let path = "/invoices/1?expires=2000000000";

        assert!(sign_path(&retired, "http://localhost", path).is_err());
        assert_ne!(sign_path(&rotated, "http://localhost", path).unwrap(), LARAVEL);
    }

    #[test]
    fn nothing_validates_without_a_key() {
        let uri: http::Uri = LARAVEL.parse().unwrap();

        assert_eq!(
            verify(
                &App::default(),
                "http://localhost",
                uri.path(),
                uri.query(),
                &[],
                UNIX_EPOCH
            ),
            Err(InvalidSignature::Incorrect)
        );
    }

    #[test]
    fn payloads_ignore_case_default_ports_and_trailing_slashes() {
        assert_eq!(payload("HTTPS://Example.com:443", "/", None), "https://example.com");
        assert_eq!(
            payload("http://example.com:80", "/users/", Some("a=1")),
            "http://example.com/users?a=1"
        );
        assert_eq!(
            payload("http://example.com:8080", "/", Some("")),
            "http://example.com:8080"
        );
    }
}
