//! In the container the app starts with an empty environment plus what `docker/app.sh` passes
//! it, so every variable it reads must be one of the launcher's fixed variables or listed in
//! `docker/app-env.list`. Otherwise a setting works under `cargo run` and is silently ignored in
//! the container.
//!
//! Some variables are read through a table of names (the AI Copilot's provider keys), so this
//! checks every string literal shaped like a variable name (`UPPER_SNAKE`), not only the
//! `env(...)` calls. A constant of that shape that isn't a variable goes in `NOT_VARIABLES`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Always set by `app.sh`, so they aren't in the list.
const FIXED: &[&str] = &[
    "APP_ENV",
    "APP_KEY",
    "APP_NAME",
    "APP_TIMEZONE",
    "DB_DATABASE",
    "DB_HOST",
    "DB_PASSWORD",
    "DB_PORT",
    "DB_USERNAME",
    "LOG_CHANNEL",
    "LOG_LEVEL",
    "REDIS_DB",
    "REDIS_HOST",
    "REDIS_PASSWORD",
    "REDIS_SERVER_PORT",
    "REDIS_URL",
    "REVERB_APP_ID",
    "REVERB_APP_SECRET",
    "STORAGE_PATH",
];

/// `UPPER_SNAKE` literals that aren't read from the environment: status and error codes,
/// file names, build-time variables, what the parity suite alone sets, and what the app sets
/// for itself (`REDIS_CACHE_DB`, from `REDIS_DB`).
const NOT_VARIABLES: &[&str] = &[
    "ACCOUNT_EXPIRED",
    "ACCOUNT_INACTIVE",
    "ACCOUNT_LOCKOUT",
    "APPLICATION_DISABLED",
    "CARGO_MANIFEST_DIR",
    "EDITOR_BASE_PATH",
    "FT_PEN",
    "INVALID_HASH",
    "INVALID_USER",
    "JSON_ACCOUNT_ACCESS_DISABLED",
    "PARITY_NOW",
    "PG_VERSION",
    "RATE_LIMIT",
    "REDIS_CACHE_DB",
    "SERVICE_OFFLINE",
    "STATUS_IN_PROGRESS",
    "TOO_MANY_LOGINS",
    "TOO_MANY_UNIQUE_IPS",
    "VARIABLE_NAME",
];

/// Read by the framework rather than the app's own code, so the scan below can't find them: the
/// OIDC sign-in's client (`laravel::auth::social`, `{PROVIDER}_CLIENT_ID` and `_SECRET`), and
/// whether cookies are HTTPS-only.
const READ_BY_THE_FRAMEWORK: &[&str] = &["OIDC_CLIENT_ID", "OIDC_CLIENT_SECRET", "SESSION_SECURE_COOKIE"];

#[test]
fn every_variable_the_app_reads_reaches_it_in_the_container() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let listed: BTreeSet<String> = std::fs::read_to_string(root.join("docker/app-env.list"))
        .unwrap()
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();

    let shaped = Regex::new(r#""([A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+)""#).unwrap();
    let mut missing: BTreeSet<String> = READ_BY_THE_FRAMEWORK
        .iter()
        .filter(|name| !listed.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    for file in rust_files(&root.join("src")) {
        // The test environment the test harness sets for itself
        if file.ends_with("src/testing.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).unwrap();
        for capture in shaped.captures_iter(&source) {
            let name = &capture[1];
            if !listed.contains(name) && !FIXED.contains(&name) && !NOT_VARIABLES.contains(&name) {
                missing.insert(name.to_owned());
            }
        }
    }
    assert!(
        missing.is_empty(),
        "add these to docker/app-env.list (or, if they aren't environment variables, to NOT_VARIABLES): {missing:?}"
    );
}

fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files
}
