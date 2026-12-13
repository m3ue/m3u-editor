//! The worker reads the editor's own `DB_*` and `REDIS_*` variables. Laravel for Rust's usual
//! variables (`DATABASE_URL`, `REDIS_URL`, `CACHE_STORE`, ...) overlap with the PHP app's names
//! but expect different values, so `docker/8.4/rust-worker.sh` starts the worker with only the
//! variables listed there.

mod database;
pub mod editor;

pub(crate) use database::{PostgresClient, postgres_client};
pub(crate) mod filesystems;
mod queue;

pub use editor::editor;
mod redis;

/// The queue the worker works (`RUST_WORKER_QUEUE`, as the editor pushes to).
pub(crate) fn queue_name() -> String {
    std::env::var("RUST_WORKER_QUEUE").unwrap_or_else(|_| queue::DEFAULT_QUEUE.into())
}

/// The queue AIOStreams resolves go on (`<RUST_WORKER_QUEUE>-aiostreams`, as the editor pushes
/// them), worked apart so a burst of resolves (each throttled by the AIOStreams rate limit)
/// can't hold up import and sync work.
pub(crate) fn aiostreams_queue_name() -> String {
    format!("{}-aiostreams", queue_name())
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

/// The queue SchedulesDirect syncs go on (`<RUST_WORKER_QUEUE>-sd`), worked by one process so
/// only one sync talks to SchedulesDirect at a time (it blocks accounts that make concurrent
/// requests for the same station and date).
pub(crate) fn schedules_direct_queue_name() -> String {
    format!("{}-sd", queue_name())
}

/// `CACHED_CONTENT_ENABLED`, as the editor's `env()` reads it: only an explicit false turns
/// cached content off.
pub(crate) fn cached_content_enabled() -> bool {
    std::env::var("CACHED_CONTENT_ENABLED")
        .map(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)"))
        .unwrap_or(true)
}

/// `AIOSTREAMS_ENABLED`, read before the application's configuration exists (the supervisor
/// list): only an explicit false turns AIOStreams off.
pub(crate) fn aiostreams_enabled() -> bool {
    std::env::var("AIOSTREAMS_ENABLED")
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

/// PHP's `env()` truthiness of a flag: `true` and `(true)` are true; `false`, `(false)`,
/// `empty` and `(empty)` are false; any other text is truthy unless it's empty or `0`.
fn env_flag(name: &str, default: bool) -> bool {
    std::env::var(name).map_or(default, |value| {
        !matches!(
            value.to_lowercase().as_str(),
            "" | "0" | "false" | "(false)" | "empty" | "(empty)"
        )
    })
}

/// `app.previous_keys` (`APP_PREVIOUS_KEYS`, comma separated, the empty ones dropped): the keys
/// a rotated `APP_KEY` replaced, which still verify the signed URLs they made.
pub(crate) fn previous_keys() -> Vec<String> {
    std::env::var("APP_PREVIOUS_KEYS")
        .unwrap_or_default()
        .split(',')
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `auth.auto_login` (`env('AUTO_LOGIN', false)`).
pub(crate) fn auto_login() -> bool {
    env_flag("AUTO_LOGIN", false)
}

/// `app.redirect_guest_to_login` (`env('REDIRECT_GUEST_TO_LOGIN', true)`): off, a guest is sent
/// to `/not-found` rather than shown where the sign-in page is (`DashboardMiddleware`).
pub(crate) fn redirect_guest_to_login() -> bool {
    env_flag("REDIRECT_GUEST_TO_LOGIN", true)
}

/// `app.login_path` (`LOGIN_PATH`, else `login`): the sign-in page's path, without slashes.
pub(crate) fn login_path() -> String {
    let path = std::env::var("LOGIN_PATH").unwrap_or_default();
    match path.trim_matches('/') {
        "" => "login".to_owned(),
        path => path.to_owned(),
    }
}

/// `services.oidc.enabled` (`OIDC_ENABLED`).
pub(crate) fn oidc_enabled() -> bool {
    env_flag("OIDC_ENABLED", false)
}

/// `config('services.oidc')`: the OIDC sign-in's options beyond its client (`OIDC_CLIENT_ID` and
/// `OIDC_CLIENT_SECRET`, which social login reads itself).
pub(crate) struct Oidc {
    /// `base_url` (`OIDC_ISSUER_URL`), whose `/.well-known/openid-configuration` names the
    /// endpoints.
    pub issuer_url: String,
    /// `OIDC_SCOPES`, a comma list (`openid,profile,email`).
    pub scopes: Vec<String>,
    pub auto_redirect: bool,
    pub auto_create_users: bool,
    pub button_label: String,
    pub hide_login_form: bool,
}

/// The `services.oidc` section.
pub(crate) fn oidc() -> Oidc {
    let scopes = std::env::var("OIDC_SCOPES").unwrap_or_else(|_| "openid,profile,email".to_owned());
    Oidc {
        issuer_url: std::env::var("OIDC_ISSUER_URL").unwrap_or_default(),
        scopes: scopes
            .split(',')
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
            .map(str::to_owned)
            .collect(),
        auto_redirect: env_flag("OIDC_AUTO_REDIRECT", false),
        auto_create_users: env_flag("OIDC_AUTO_CREATE_USERS", true),
        button_label: std::env::var("OIDC_BUTTON_LABEL").unwrap_or_else(|_| "Login with SSO".to_owned()),
        hide_login_form: env_flag("OIDC_HIDE_LOGIN_FORM", false),
    }
}

/// `auth.auto_login_email` (`AUTO_LOGIN_EMAIL`, else the default install's `admin@test.com`).
pub(crate) fn auto_login_email() -> String {
    std::env::var("AUTO_LOGIN_EMAIL").unwrap_or_else(|_| "admin@test.com".into())
}

/// A whole-number setting from the environment, or `default` when unset or invalid.
/// `API_VERSION` (`config('scramble.info.version')`): the API docs' version, when set.
pub(crate) fn api_version() -> Option<String> {
    std::env::var("API_VERSION")
        .ok()
        .filter(|version| !version.trim().is_empty())
}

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

/// Decodes what [`encode_userinfo`] encoded.
pub(crate) fn decode_userinfo(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(escaped) => {
                decoded.push(escaped);
                index += 3;
            }
            None => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_what_it_encodes() {
        assert_eq!(
            super::decode_userinfo(&super::encode_userinfo("p@ss:w/rd#1 é")),
            "p@ss:w/rd#1 é"
        );
        assert_eq!(super::decode_userinfo("100%"), "100%");
    }

    #[test]
    fn encodes_reserved_characters() {
        assert_eq!(super::encode_userinfo("p@ss:w/rd#1"), "p%40ss%3Aw%2Frd%231");
        assert_eq!(super::encode_userinfo("plain-Pass_1.~"), "plain-Pass_1.~");
    }
}
