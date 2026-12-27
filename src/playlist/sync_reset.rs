//! The `SkipIfSyncReset` guard: each reset is recorded on the Redis connection, which every
//! process shares (`{REDIS_PREFIX}sync-reset:{database}:{Model}:{id}`, holding the reset's
//! `microtime(true)`), so queued work for the model stops like a guarded PHP chain did.

use laravel::redis;
use laravel::time::Timestamp;

/// `SkipIfSyncReset::RESET_TTL_HOURS`, in seconds.
const RESET_TTL: i64 = 24 * 3600;

/// A model's reset key, under the editor's Redis prefix (`REDIS_PREFIX`). It names the
/// database, since ids are only unique within one. The tests share a Redis database while each
/// has a copy of the database numbered from 1, which later tests reuse, so each test's own
/// prefix keeps one test's resets from another's.
async fn key(model: &str, id: i64) -> laravel::Result<String> {
    // The catalog has no model
    let database: String = laravel::db::query!("SELECT current_database()")
        .scalar()
        .await?
        .unwrap_or_default();
    let prefix = crate::config::editor()
        .redis_prefix
        .unwrap_or_else(|| "m3u_editor_database_".into());
    Ok(format!("{prefix}sync-reset:{database}:{model}:{id}"))
}

/// Whether the model's sync was reset after `queued_at` (a `microtime(true)` value).
pub async fn was_reset(model: &str, id: i64, queued_at: f64) -> laravel::Result<bool> {
    let reset_at: Option<String> = redis::default_connection()?
        .eval("return redis.call('get', KEYS[1])")
        .key(key(model, id).await?)
        .await?;

    Ok(reset_at
        .and_then(|value| value.parse::<f64>().ok())
        .is_some_and(|reset_at| reset_at > queued_at))
}

/// Whether the import queued at `queued_at` lost its playlist to a reset. One without a time
/// (the console's) can't be.
pub async fn import_was_reset(playlist_id: i64, queued_at: Option<f64>) -> laravel::Result<bool> {
    match queued_at {
        Some(queued_at) => was_reset("Playlist", playlist_id, queued_at).await,
        None => Ok(false),
    }
}

/// The real clock as `microtime(true)`, as resets are recorded: work queued after a reset
/// stamps its `queued_at` with it, so it's never older than the reset.
pub fn now() -> f64 {
    Timestamp::now().as_microsecond() as f64 / 1_000_000.0
}

/// `SkipIfSyncReset::recordReset()`: the reset's time (`microtime(true)`, the real clock), for a day.
pub async fn record_reset(model: &str, id: i64) -> laravel::Result<()> {
    let reset_at = now();
    let _: Option<String> = redis::default_connection()?
        .eval("return redis.call('set', KEYS[1], ARGV[1], 'EX', ARGV[2])")
        .key(key(model, id).await?)
        .arg(reset_at.to_string())
        .arg(RESET_TTL)
        .await?;
    Ok(())
}
