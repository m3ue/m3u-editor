use laravel::config::queue::{DatabaseFailedJobs, Queue, RedisQueue};
use laravel::config::{self, Env};
use laravel::time::ToSpan;

/// The queue the app's jobs go on. Its name is the PHP app's, which pushed this app's jobs
/// there, and stays so jobs waiting in Redis across an upgrade are still worked.
pub const DEFAULT_QUEUE: &str = "rust";

#[config::section]
fn queue(_env: &Env) -> Queue {
    let mut queue = Queue::from_env(&Env::default());
    queue.default = "redis".into();
    queue.add_connection("redis", RedisQueue::new().queue(DEFAULT_QUEUE).block_for(5.seconds()));
    // PHP owns `failed_jobs` with a different schema; writing there fails and loses the failure.
    queue.failed = DatabaseFailedJobs {
        connection: None,
        table: "rust_failed_jobs".into(),
    }
    .into();

    queue
}
