//! The worker reads the editor's own `DB_*` and `REDIS_*` variables. Laravel for Rust's usual
//! variables (`DATABASE_URL`, `REDIS_URL`, `CACHE_STORE`, ...) overlap with the PHP app's names
//! but expect different values, so `docker/8.4/rust-worker.sh` starts the worker with only the
//! variables listed there.

mod database;
pub mod editor;
pub(crate) mod filesystems;
mod queue;

pub use editor::editor;
mod redis;

/// The queue the worker works (`RUST_WORKER_QUEUE`, as the editor pushes to).
pub(crate) fn queue_name() -> String {
    std::env::var("RUST_WORKER_QUEUE").unwrap_or_else(|_| queue::DEFAULT_QUEUE.into())
}

/// The queue cached content downloads go on (`<RUST_WORKER_QUEUE>-cache`, as the editor pushes
/// them).
pub(crate) fn cache_queue_name() -> String {
    format!("{}-cache", queue_name())
}

/// The queue DVR post-processing and comskip go on (`<RUST_WORKER_QUEUE>-dvr`, as the editor
/// pushes them), worked apart so an hour of comskip can't hold up import and sync work.
pub(crate) fn dvr_queue_name() -> String {
    format!("{}-dvr", queue_name())
}

/// `CACHED_CONTENT_ENABLED`, as the editor's `env()` reads it: only an explicit false turns
/// cached content off.
pub(crate) fn cached_content_enabled() -> bool {
    std::env::var("CACHED_CONTENT_ENABLED")
        .map(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)"))
        .unwrap_or(true)
}

/// `services.schedules_direct.enabled` (`SCHEDULES_DIRECT_ENABLED`): only an explicit false
/// turns SchedulesDirect syncing off.
pub(crate) fn schedules_direct_enabled() -> bool {
    std::env::var("SCHEDULES_DIRECT_ENABLED")
        .map(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)"))
        .unwrap_or(true)
}

/// A whole-number setting from the environment, or `default` when unset or invalid.
pub(crate) fn env_number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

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
