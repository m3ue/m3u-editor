//! The editor's `SkipIfSyncReset` guard. When the Rust worker is enabled, the editor also
//! records each reset on the worker's Redis connection (`sync-reset:{Model}:{id}`, holding
//! the reset's `microtime(true)`), so queued Rust work can stop like a guarded PHP chain.

use laravel::redis;
use laravel::time::Timestamp;

use crate::support::php_cache;

/// `SkipIfSyncReset::RESET_TTL_HOURS`, in seconds.
const RESET_TTL: i64 = 24 * 3600;

/// Whether the model's sync was reset after `queued_at` (a `microtime(true)` value).
pub async fn was_reset(model: &str, id: i64, queued_at: f64) -> laravel::Result<bool> {
    let reset_at: Option<String> = redis::default_connection()?
        .eval("return redis.call('get', KEYS[1])")
        .key(format!("sync-reset:{model}:{id}"))
        .await?;

    Ok(reset_at
        .and_then(|value| value.parse::<f64>().ok())
        .is_some_and(|reset_at| reset_at > queued_at))
}

/// `SkipIfSyncReset::recordReset()`: the reset's time (`microtime(true)`, the real clock) in
/// the editor's cache and on the worker's connection, each for a day.
pub async fn record_reset(model: &str, id: i64) -> laravel::Result<()> {
    let reset_at = Timestamp::now().as_microsecond() as f64 / 1_000_000.0;
    let name = format!("sync-reset:{model}:{id}");
    php_cache::put(&name, &serde_json::json!(reset_at), RESET_TTL).await;
    let _: Option<String> = redis::default_connection()?
        .eval("return redis.call('set', KEYS[1], ARGV[1], 'EX', ARGV[2])")
        .key(name)
        .arg(reset_at.to_string())
        .arg(RESET_TTL)
        .await?;
    Ok(())
}
