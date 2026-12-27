//! The root URL the editor's `url('')` gives for a request.
//!
//! The editor trusts a reverse proxy's `X-Forwarded-Host`, `-Port` and `-Prefix` from any
//! client (`AppServiceProvider::trustForwardedHostHeaders()`), each by its first
//! comma-separated value, as Symfony's `Request` reads them. The scheme comes from its own
//! header checks (`detectHttpsFromHeaders()`), which also set the `HTTPS` server variable that
//! decides the default port.

use laravel::prelude::*;

/// `url('')` for the request: scheme, host, port unless it's the scheme's default, and any
/// forwarded prefix.
pub(crate) fn root_url(request: &Request) -> String {
    let authority = request.uri().authority().map(|authority| authority.as_str().to_owned());
    root(|name| request.header(name), authority.as_deref())
}

/// `getSchemeAndHttpHost()`: [`root_url`] without the forwarded prefix.
pub(crate) fn scheme_and_host(request: &Request) -> String {
    let authority = request.uri().authority().map(|authority| authority.as_str().to_owned());
    origin(|name| request.header(name), authority.as_deref())
}

/// Whether the visitor connects over HTTPS (`$request->isSecure()`).
pub(crate) fn is_https(request: &Request) -> bool {
    detects_https(&|name: &str| request.header(name))
}

/// [`root_url`] from the request's headers; `authority` stands in for the `Host` header when
/// there's none (HTTP/2).
fn root<'a>(header: impl Fn(&str) -> Option<&'a str>, authority: Option<&str>) -> String {
    let prefix = forwarded(&header, "x-forwarded-prefix").unwrap_or_default();
    format!("{}{}", origin(&header, authority), prefix.trim_end_matches('/'))
        .trim_end_matches('/')
        .to_owned()
}

/// The scheme, host and port (not the scheme's default) of [`root`].
fn origin<'a>(header: impl Fn(&str) -> Option<&'a str>, authority: Option<&str>) -> String {
    let https = detects_https(&header);
    let host_header = header("host")
        .filter(|host| !host.is_empty())
        .or(authority)
        .unwrap_or_default();
    let forwarded_host = forwarded(&header, "x-forwarded-host");

    // `getHost()` and `getPort()`: the forwarded port wins over the forwarded host's own
    let host = host(forwarded_host.unwrap_or(host_header));
    let port = match forwarded(&header, "x-forwarded-port") {
        Some(port) => self::port(&format!("0.0.0.0:{port}"), https),
        None => self::port(forwarded_host.unwrap_or(host_header), https),
    };
    let http_host = if (!https && port == "80") || (https && port == "443") {
        host
    } else {
        format!("{host}:{port}")
    };

    let scheme = if https { "https" } else { "http" };
    format!("{scheme}://{http_host}")
}

/// A trusted forwarded header's first value (Symfony's `getTrustedValues()[0]`).
fn forwarded<'a>(header: &impl Fn(&str) -> Option<&'a str>, name: &str) -> Option<&'a str> {
    header(name)
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// `AppServiceProvider::detectHttpsFromHeaders()`.
fn detects_https<'a>(header: &impl Fn(&str) -> Option<&'a str>) -> bool {
    let equals = |name: &str, expected: &str| {
        header(name).is_some_and(|value| !value.is_empty() && value.to_lowercase() == expected)
    };
    equals("x-forwarded-proto", "https")
        || equals("x-forwarded-scheme", "https")
        || equals("x-forwarded-ssl", "on")
        || equals("front-end-https", "on")
        || header("forwarded").is_some_and(|value| value.to_lowercase().contains("proto=https"))
        || header("x-forwarded-port") == Some("443")
}

/// Symfony's `getHost()`: lowercase, without a trailing `:port`.
fn host(host: &str) -> String {
    let host = host.trim();
    let without_port = match host.rfind(':') {
        Some(colon) if colon + 1 < host.len() && host[colon + 1..].bytes().all(|byte| byte.is_ascii_digit()) => {
            &host[..colon]
        }
        _ => host,
    };
    without_port.to_lowercase()
}

/// Symfony's `getPort()`, as text (`80 == $port` compares it loosely): the `Host` header's
/// port, else the scheme's default.
fn port(host: &str, secure: bool) -> String {
    let colon = if host.starts_with('[') {
        host.rfind(']')
            .and_then(|bracket| host[bracket..].find(':').map(|offset| bracket + offset))
    } else {
        host.rfind(':')
    };
    if let Some(colon) = colon {
        let port = &host[colon + 1..];
        // `$port = substr(...)` is falsy for "" and "0"
        if !port.is_empty() && port != "0" {
            return php_int(port).to_string();
        }
    }
    if secure { "443" } else { "80" }.to_owned()
}

/// `(int) $value`: the leading digits, or 0.
fn php_int(value: &str) -> i64 {
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::root;

    fn url(headers: &[(&str, &str)]) -> String {
        root(
            |name| {
                headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| *value)
            },
            None,
        )
    }

    /// `url('')` from the editor under PHP's built-in server, for each set of headers.
    #[test]
    fn matches_the_editor() {
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("Host", "editor.test:36400")], "http://editor.test:36400"),
            (&[("Host", "Editor.TEST")], "http://editor.test"),
            (&[("Host", "editor.test:80")], "http://editor.test"),
            (
                &[("Host", "editor.test:443"), ("X-Forwarded-Proto", "https")],
                "https://editor.test",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Proto", "https")],
                "https://editor.test",
            ),
            (
                &[("Host", "10.0.0.5:36400"), ("X-Forwarded-Host", "tv.example.com")],
                "http://tv.example.com",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com"),
                    ("X-Forwarded-Proto", "https"),
                ],
                "https://tv.example.com",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com:8443"),
                    ("X-Forwarded-Proto", "https"),
                ],
                "https://tv.example.com:8443",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com"),
                    ("X-Forwarded-Port", "8080"),
                ],
                "http://tv.example.com:8080",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com:9000"),
                    ("X-Forwarded-Port", "8080"),
                ],
                "http://tv.example.com:8080",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Port", "443")],
                "https://editor.test",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Port", "8080")],
                "http://editor.test:8080",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Port", "443")],
                "https://editor.test",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Port", "abc")],
                "http://editor.test:0",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Port", "0")],
                "http://editor.test",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Port", "8080abc")],
                "http://editor.test:8080",
            ),
            (
                &[
                    ("Host", "editor.test"),
                    ("X-Forwarded-Proto", "https"),
                    ("X-Forwarded-Port", "80"),
                ],
                "https://editor.test:80",
            ),
            (
                &[
                    ("Host", "editor.test:443"),
                    ("X-Forwarded-Proto", "https"),
                    ("X-Forwarded-Host", "tv.example.com:443"),
                ],
                "https://tv.example.com",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Host", "TV.Example.COM")],
                "http://tv.example.com",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Host", "[::1]:9000")],
                "http://[::1]:9000",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-For", "9.9.9.9")],
                "http://editor.test",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Ssl", "on")],
                "https://editor.test:36400",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Scheme", "https")],
                "https://editor.test",
            ),
            (
                &[("Host", "editor.test"), ("Forwarded", "for=1.2.3.4;proto=https")],
                "https://editor.test",
            ),
            // The whole value must be "https"
            (
                &[("Host", "editor.test"), ("X-Forwarded-Proto", "https, http")],
                "http://editor.test",
            ),
            // The first of several forwarded values
            (
                &[
                    ("Host", "editor.test"),
                    ("X-Forwarded-Host", "a.example.com, b.example.com"),
                ],
                "http://a.example.com",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Prefix", "/a, /b")],
                "http://editor.test:36400/a",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Prefix", "/m3u/")],
                "http://editor.test:36400/m3u",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Prefix", "/")],
                "http://editor.test",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Prefix", "m3u")],
                "http://editor.test:36400m3u",
            ),
            (&[("Host", "[::1]:36400")], "http://[::1]:36400"),
        ];
        for (headers, expected) in cases {
            assert_eq!(url(headers), *expected, "{headers:?}");
        }
    }
}
