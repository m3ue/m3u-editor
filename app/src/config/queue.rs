use laravel::config::queue::{DatabaseFailedJobs, Queue, RedisQueue};
use laravel::config::{self, Env};
use laravel::time::ToSpan;

/// The queue the PHP editor pushes Rust jobs onto (`RUST_WORKER_QUEUE` on both sides).
pub const DEFAULT_QUEUE: &str = "rust";

#[config::section]
fn queue(env: &Env) -> Queue {
    let name: String = env.get("RUST_WORKER_QUEUE").unwrap_or_else(|| DEFAULT_QUEUE.into());

    let mut queue = Queue::from_env(&Env::default());
    queue.default = "redis".into();
    queue.add_connection("redis", RedisQueue::new().queue(name).block_for(5.seconds()));
    // PHP owns `failed_jobs` with a different schema; writing there fails and loses the failure.
    queue.failed = DatabaseFailedJobs {
        connection: None,
        table: "rust_failed_jobs".into(),
    }
    .into();

    queue
}
