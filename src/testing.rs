//! The test application (`#[laravel::test]` builds each test's from `create`): the worker's own
//! configuration for the `testing` environment, with each test on its own copy of the test
//! database, built from the editor's schema (`database/schema/postgres-schema.sql`, dumped from
//! the PHP migrations) and rolled back when the test ends.

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub fn create() -> Application {
    let app = configure().create();
    // As `main` does, for the API docs
    laravel_openapi::remember_routes(&app);
    app
}

pub fn configure() -> ApplicationBuilder {
    // Every test's application keeps its Redis keys (the editor's cache, the rate limits, the
    // proxy's counts) under prefixes of its own, since the tests run side by side on one
    // Redis database and their records' ids repeat from one test database to the next
    let prefix = format!("test_{}_", laravel::str::uuid().simple());
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        // The app keeps its cache in Redis (`crate::configure()`); each test keeps its own
        .with_config(|config, _| {
            config.cache.default = "memory".into();
            config.session.driver = laravel::config::session::Driver::Memory;
        })
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("BROADCAST_CONNECTION", "discard"),
            ("FEATURE_STORE", "memory"),
            ("OTEL_SDK_DISABLED", "true"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("WORKFLOW_STORE", "memory"),
            // The copies are `m3ue_rust_test_1` and so on, on the `.env.testing` server
            ("DB_DATABASE", "m3ue_rust_test"),
            // Redis (the sync reset guard, locks) on a database of its own, never the editor's
            // 0 and 1, on the `.env.testing` server
            ("REDIS_DB", "15"),
            ("REDIS_CACHE_DB", "15"),
            // The editor's storage (the `local` disk is its `app/private`), for code that needs
            // real paths, under the ignored build directory
            (
                "STORAGE_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-storage/storage"),
            ),
            // Cached copies the tests put on disk, under the ignored build directory
            (
                "CACHE_STORAGE_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-storage/cache"),
            ),
            // Recordings the DVR tests post-process and run comskip on, which need real paths (a faked disk has none)
            (
                "DVR_STORAGE_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-storage/dvr"),
            ),
            // A stand-in comskip (see the script), capped so its "slow" case times out
            (
                "DVR_COMSKIP_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake-comskip.sh"),
            ),
            ("DVR_COMSKIP_TIMEOUT_SECONDS", "2"),
            // A stand-in ffmpeg that joins the concat list's files (see the script)
            (
                "DVR_FFMPEG_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake-ffmpeg.sh"),
            ),
        ])
        .with_envs([
            ("REDIS_PREFIX", format!("{prefix}database_")),
            ("CACHE_PREFIX", format!("{prefix}cache_")),
        ])
        .refresh_database()
}
