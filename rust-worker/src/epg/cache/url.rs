//! `filter_var($value, FILTER_VALIDATE_URL)` as PHP 8.4 applies it to programme `<url>`s.
//!
//! PHP first rejects any character outside RFC 1738's set, then parses the URL: http(s) need
//! a valid hostname (or bracketed IPv6), any other scheme needs a host unless it is `mailto`,
//! `news` or `file`, and user info and ports must be well formed.

use std::net::Ipv6Addr;

pub fn is_valid(url: &str) -> bool {
    if url.is_empty() || !url.bytes().all(is_allowed) {
        return false;
    }

    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if !is_scheme(scheme) {
        return false;
    }

    let host = match rest.strip_prefix("//") {
        Some(after) => {
            let authority = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
            match authority_host(authority) {
                Ok(host) => host,
                Err(()) => return false,
            }
        }
        None => None,
    };

    let scheme = scheme.to_ascii_lowercase();
    match host {
        Some(host) if scheme == "http" || scheme == "https" => is_hostname(host),
        Some(_) => true,
        None => matches!(scheme.as_str(), "mailto" | "news" | "file"),
    }
}

/// RFC 1738 characters PHP's URL filter keeps: alphanumerics, `$-_.+!*'(),{}|\^~[]` and
/// `` ` ``, `<>#%"` and `;/?:@&=`.
fn is_allowed(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"$-_.+!*'(),{}|\\^~[]`<>#%\";/?:@&=".contains(&byte)
}

fn is_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// The host of `[user[:pass]@]host[:port]`, `None` when empty, or `Err` when the user info or
/// port would make `parse_url()` (or the filter's user info check) fail.
fn authority_host(authority: &str) -> Result<Option<&str>, ()> {
    let host_and_port = match authority.rsplit_once('@') {
        Some((user_info, host_and_port)) => {
            if !user_info.split(':').all(is_user_info) {
                return Err(());
            }
            host_and_port
        }
        None => authority,
    };

    let host = if host_and_port.starts_with('[') {
        let end = host_and_port.find(']').ok_or(())?;
        let (host, after) = host_and_port.split_at(end + 1);
        if !after.is_empty() {
            port(after.strip_prefix(':').ok_or(())?)?;
        }
        if host[1..host.len() - 1].parse::<Ipv6Addr>().is_err() {
            return Err(());
        }
        return Ok(Some(host));
    } else {
        match host_and_port.rsplit_once(':') {
            Some((host, value)) => {
                port(value)?;
                host
            }
            None => host_and_port,
        }
    };

    Ok((!host.is_empty()).then_some(host))
}

fn port(value: &str) -> Result<(), ()> {
    if value.is_empty() {
        return Ok(());
    }
    match value.parse::<u32>() {
        Ok(port) if value.bytes().all(|byte| byte.is_ascii_digit()) && port <= 65535 => Ok(()),
        _ => Err(()),
    }
}

/// Unreserved, sub-delims, `:` and `%XX` escapes.
fn is_user_info(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                    return false;
                }
                i += 3;
                continue;
            }
            byte if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=".contains(&byte) => {}
            _ => return false,
        }
        i += 1;
    }
    true
}

/// `_php_filter_validate_domain($host, FILTER_FLAG_HOSTNAME)`, or a bracketed IPv6 address.
fn is_hostname(host: &str) -> bool {
    if host.starts_with('[') {
        return true;
    }

    let host = host.strip_suffix('.').unwrap_or(host).as_bytes();
    if host.is_empty() || host.len() > 253 || !host[0].is_ascii_alphanumeric() {
        return false;
    }

    host.split(|&byte| byte == b'.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label[0].is_ascii_alphanumeric()
            && label[label.len() - 1].is_ascii_alphanumeric()
            && label.iter().all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_php_filter_validate_url() {
        // Expectations from PHP 8.4: filter_var($url, FILTER_VALIDATE_URL) !== false
        for (url, expected) in [
            ("http://example.com", true),
            ("https://example.com/a b", false),
            ("https://ex_ample.com/x", false),
            ("http://-bad.com", false),
            ("http://exa mple.com", false),
            ("ftp://host/file", true),
            ("mailto:me@example.com", true),
            ("file:///etc/hosts", true),
            ("news:comp.lang", true),
            ("urn:isbn:123", false),
            ("http://user:pa ss@host.com", false),
            ("http://host.com:99999/", false),
            ("http://host.com:abc/", false),
            ("http://[::1]/x", true),
            ("http://[zz]/x", false),
            ("www.example.com", false),
            ("/relative/path", false),
            ("http://例子.测试/", false),
            ("https://img.test/a.png?x=1&y=2#f", true),
            ("http://a..b.com", false),
            ("http://a.b.com.", true),
            ("http://123.45.67.89:8080/p", true),
            ("javascript:alert(1)", false),
            ("http://host.com/%zz", true),
            ("http://host.com/{x}", true),
        ] {
            assert_eq!(is_valid(url), expected, "{url}");
        }
    }
}
