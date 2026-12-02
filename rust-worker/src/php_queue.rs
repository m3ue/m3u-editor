//! Pushes jobs onto the PHP editor's Redis queue.
//!
//! Laravel PHP runs a payload whose `job` is `Class@method` by calling
//! `$class->method(Job $job, array $data)`, so no PHP `serialize()` output is needed. The keys
//! and the two `RPUSH`es match PHP's `RedisQueue::pushRaw` Lua script.

use std::time::{SystemTime, UNIX_EPOCH};

use laravel::{redis, str};
use serde_json::{Value, json};

/// The editor's `database.redis.options.prefix`: `env('REDIS_PREFIX', 'm3u_editor_database_')`.
fn php_redis_prefix() -> String {
    std::env::var("REDIS_PREFIX").unwrap_or_else(|_| "m3u_editor_database_".into())
}

pub async fn push(queue: &str, job: &str, data: Value) -> laravel::Result<()> {
    let id = str::uuid().to_string();
    let pushed_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let payload = json!({
        "uuid": id,
        "id": id,
        "displayName": job,
        "job": job,
        "maxTries": 1,
        "maxExceptions": null,
        "failOnTimeout": false,
        "backoff": null,
        "timeout": null,
        "data": data,
        "attempts": 0,
        "pushedAt": format!("{pushed_at:.4}"),
        "tags": ["rust"],
        "type": "job",
    });

    let available = format!("{}queues:{queue}", php_redis_prefix());
    let () = redis::default_connection()?
        .eval("redis.call('rpush', KEYS[1], ARGV[1]) redis.call('rpush', KEYS[2], 1)")
        .key(&available)
        .key(format!("{available}:notify"))
        .arg(payload.to_string())
        .await?;

    Ok(())
}
