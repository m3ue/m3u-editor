//! Pushes jobs onto the PHP editor's Redis queue.
//!
//! Laravel PHP runs a payload whose `job` is `Class@method` by calling
//! `$class->method(Job $job, array $data)`, so no PHP `serialize()` output is needed. The keys
//! and the two `RPUSH`es match PHP's `RedisQueue::pushRaw` Lua script.

use std::sync::{Arc, Mutex};

use crate::support::app_time;
use laravel::{redis, str};
use serde_json::{Value, json};

/// The pushes a [`fake`] records instead of queueing them: `(queue, job, data)`.
type Recorded = Arc<Mutex<Vec<(String, String, Value)>>>;

static FAKE: Mutex<Option<Recorded>> = Mutex::new(None);

/// Records the editor callbacks pushed from here on instead of queueing them (the parity
/// consoles, which must not reach the editor's queue). Dropping it stops recording.
pub struct Fake(Recorded);

pub fn fake() -> Fake {
    let recorded = Recorded::default();
    *FAKE.lock().expect("callbacks fake lock") = Some(recorded.clone());
    Fake(recorded)
}

impl Fake {
    /// The pushes so far, as `(job, data)`, emptying the record.
    pub fn take(&self) -> Vec<(String, Value)> {
        let mut recorded = self.0.lock().expect("callbacks fake lock");
        recorded.drain(..).map(|(_, job, data)| (job, data)).collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        *FAKE.lock().expect("callbacks fake lock") = None;
    }
}

/// The editor's `database.redis.options.prefix`: `env('REDIS_PREFIX', 'm3u_editor_database_')`.
fn php_redis_prefix() -> String {
    std::env::var("REDIS_PREFIX").unwrap_or_else(|_| "m3u_editor_database_".into())
}

pub async fn push(queue: &str, job: &str, data: Value) -> laravel::Result<()> {
    let recording = FAKE.lock().expect("callbacks fake lock").clone();
    if let Some(recorded) = recording {
        recorded
            .lock()
            .expect("callbacks fake lock")
            .push((queue.to_owned(), job.to_owned(), data));
        return Ok(());
    }
    let id = str::uuid().to_string();
    let pushed_at = app_time::instant().as_duration().as_secs_f64();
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

/// `RustWorker::resumeChain()`: the steps a worker run was handed (`then`), then the next job of the PHP chain a worker run took over (the
/// `chain` its context carries, from `takeChain()`), dispatched by the editor. Nothing to do
/// when the job wasn't part of a chain.
pub async fn resume_chain(context: &Value) -> laravel::Result<()> {
    // The worker's own steps after the run (`follow_ups`)
    let steps = crate::playlist::follow_ups::from_context(context);
    if !steps.is_empty() {
        Box::pin(crate::playlist::follow_ups::run(steps)).await?;
    }
    match context.get("chain").and_then(Value::as_str) {
        Some(chain) if !chain.is_empty() => {
            push(
                "default",
                "App\\Jobs\\RustWorker\\PanelJobRequested@handle",
                serde_json::json!({ "job": "resume_chain", "data": { "chain": chain } }),
            )
            .await
        }
        _ => Ok(()),
    }
}

/// `RustWorker::failChain()`: the catch callbacks of the PHP chain a failed worker run took over
/// (the `chain` its context carries, from `takeChain()`), run by the editor with `message` as
/// the exception. Nothing to do when the job wasn't part of a chain.
pub async fn fail_chain(context: &Value, message: &str) -> laravel::Result<()> {
    match context.get("chain").and_then(Value::as_str) {
        Some(chain) if !chain.is_empty() => {
            push(
                "default",
                "App\\Jobs\\RustWorker\\PanelJobRequested@handle",
                serde_json::json!({ "job": "fail_chain", "data": { "chain": chain, "message": message } }),
            )
            .await
        }
        _ => Ok(()),
    }
}
