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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_like_php() {
        assert_eq!(urlencode("a b&c/é~"), "a+b%26c%2F%C3%A9%7E");
        assert_eq!(rawurlencode("a b&c/é~"), "a%20b%26c%2F%C3%A9~");
    }
}
