//! The worker reads the editor's own `DB_*` and `REDIS_*` variables. Laravel for Rust's usual
//! variables (`DATABASE_URL`, `REDIS_URL`, `CACHE_STORE`, ...) overlap with the PHP app's names
//! but expect different values, so `docker/8.4/rust-worker.sh` starts the worker with only the
//! variables listed there.

mod database;
mod queue;
mod redis;

/// Percent-encodes a URL userinfo component, so passwords such as `p@ss` survive.
pub(crate) fn encode_userinfo(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn encodes_reserved_characters() {
        assert_eq!(super::encode_userinfo("p@ss:w/rd#1"), "p%40ss%3Aw%2Frd%231");
        assert_eq!(super::encode_userinfo("plain-Pass_1.~"), "plain-Pass_1.~");
    }
}
