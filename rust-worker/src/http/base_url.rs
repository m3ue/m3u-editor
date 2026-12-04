//! The root URL the editor's `url('')` gives for a request.
//!
//! The editor trusts every proxy (`trustProxies(at: ['*'])`), but its URL generator caches the
//! root on first use, and that use comes while the app boots, before the `TrustProxies`
//! middleware runs. So the editor's URLs keep the request's own `Host` and ignore
//! `X-Forwarded-Host`, `-Port` and `-Prefix`. The scheme comes from `AppServiceProvider`'s own
//! header checks (`detectHttpsFromHeaders()`), which also set the `HTTPS` server variable that
//! decides the default port.

use laravel::http::Request;

/// `url('')` for the request: scheme, host, and port unless it's the scheme's default.
pub(crate) fn root_url(request: &Request) -> String {
    let authority = request.uri().authority().map(|authority| authority.as_str().to_owned());
    root(|name| request.header(name), authority.as_deref())
}

/// [`root_url`] from the request's headers; `authority` stands in for the `Host` header when
/// there's none (HTTP/2).
fn root<'a>(header: impl Fn(&str) -> Option<&'a str>, authority: Option<&str>) -> String {
    let https = detects_https(&header);
    let host_header = header("host")
        .filter(|host| !host.is_empty())
        .or(authority)
        .unwrap_or_default();

    let host = host(host_header);
    let port = port(host_header, https);
    let http_host = if (!https && port == "80") || (https && port == "443") {
        host
    } else {
        format!("{host}:{port}")
    };

    let scheme = if https { "https" } else { "http" };
    format!("{scheme}://{http_host}")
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
                "http://10.0.0.5:36400",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com"),
                    ("X-Forwarded-Proto", "https"),
                ],
                "https://10.0.0.5:36400",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com:8443"),
                    ("X-Forwarded-Proto", "https"),
                ],
                "https://10.0.0.5:36400",
            ),
            (
                &[
                    ("Host", "10.0.0.5:36400"),
                    ("X-Forwarded-Host", "tv.example.com"),
                    ("X-Forwarded-Port", "8080"),
                ],
                "http://10.0.0.5:36400",
            ),
            (
                &[("Host", "editor.test"), ("X-Forwarded-Port", "443")],
                "https://editor.test",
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
            (
                &[
                    ("Host", "editor.test"),
                    ("X-Forwarded-Host", "a.example.com, b.example.com"),
                ],
                "http://editor.test",
            ),
            (
                &[("Host", "editor.test:36400"), ("X-Forwarded-Prefix", "/m3u/")],
                "http://editor.test:36400",
            ),
            (&[("Host", "[::1]:36400")], "http://[::1]:36400"),
        ];
        for (headers, expected) in cases {
            assert_eq!(url(headers), *expected, "{headers:?}");
        }
    }
}
