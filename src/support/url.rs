//! URL encoding as the editor's PHP does it.

/// `urlencode()`: RFC 1738, so spaces become `+`.
pub fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => encoded.push(byte as char),
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `rawurldecode()`.
pub fn rawurldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("00");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `rawurlencode()` (RFC 3986, spaces as `%20`), as Guzzle encodes query values too.
pub fn rawurlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// The root `route()` and `url()` build on off a request (`configureConsoleBaseUrl()`, as the
/// editor's queue workers run): `APP_URL` with `APP_PORT` added when it isn't HTTPS and doesn't
/// name a port already.
pub fn console_root() -> String {
    let editor = crate::config::editor();
    let mut url = editor
        .app_url
        .unwrap_or_else(|| "http://localhost".into())
        .trim_end_matches('/')
        .to_owned();
    let port = editor.app_port.unwrap_or_else(|| "36400".into());
    let parts = crate::support::php_url::parts(&url);
    if !port.is_empty() && port != "0" && parts.port.is_none() && parts.scheme.as_deref() != Some("https") {
        url.push(':');
        url.push_str(&port);
    }
    url
}

/// `URL::signedRoute($name, $parameters, absolute: false)` for a route's path (and query): the
/// path with its `signature`, or the path unsigned without an `APP_KEY` to sign with.
pub fn signed_relative(path: &str) -> String {
    laravel_http::url::sign_relative(path).unwrap_or_else(|_| path.to_owned())
}

/// `hasValidRelativeSignatureWhileIgnoring()` for a URL the app stored rather than received:
/// its path and query signed with this app's key, whatever host it names.
pub fn has_valid_relative_signature(url: &str, ignore: &[&str]) -> bool {
    let Some(path) = crate::support::php_url::path(url) else {
        return false;
    };
    let ignore: Vec<String> = ignore.iter().map(|name| (*name).to_owned()).collect();
    laravel_http::routing::signed::verify(
        &laravel::config().app,
        "",
        path,
        crate::support::php_url::query(url),
        &ignore,
        std::time::SystemTime::now(),
    )
    .is_ok()
}

/// `parse_url($url, PHP_URL_HOST)`.
pub fn host(url: &str) -> Option<String> {
    let rest = if let Some(at) = url.find("://") {
        &url[at + 3..]
    } else {
        url.strip_prefix("//")?
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if host.starts_with('[') {
        &host[..host.find(']').map_or(host.len(), |end| end + 1)]
    } else {
        host.split(':').next().unwrap_or(host)
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// `parse_url($url, PHP_URL_PATH)`, empty without one.
pub fn path(url: &str) -> String {
    let rest = match url.find("://") {
        Some(at) => &url[at + 3..],
        None => url.strip_prefix("//").unwrap_or(url),
    };
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    rest.find('/').map(|at| rest[at..].to_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_php() {
        assert_eq!(urlencode("a b&c/é~"), "a+b%26c%2F%C3%A9%7E");
        assert_eq!(rawurlencode("a b&c/é~"), "a%20b%26c%2F%C3%A9~");
    }
}
