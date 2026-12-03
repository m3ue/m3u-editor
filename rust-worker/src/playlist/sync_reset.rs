//! The editor's `SkipIfSyncReset` guard. When the Rust worker is enabled, the editor also
//! records each reset on the worker's Redis connection (`sync-reset:{Model}:{id}`, holding
//! the reset's `microtime(true)`), so queued Rust work can stop like a guarded PHP chain.

use laravel::redis;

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
