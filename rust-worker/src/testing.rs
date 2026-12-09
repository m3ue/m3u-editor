//! The test application (`#[laravel::test]` builds each test's from `create`): the worker's own
//! configuration for the `testing` environment, with each test on its own copy of the test
//! database, built from the editor's schema (`database/schema/postgres-schema.sql`, dumped from
//! the PHP migrations) and rolled back when the test ends.

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    crate::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("BROADCAST_CONNECTION", "discard"),
            ("CACHE_STORE", "memory"),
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
            // Cached copies the tests put on disk, under the ignored build directory
            (
                "CACHE_STORAGE_PATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/target/test-storage/cache"),
            ),
        ])
        .refresh_database()
}
