use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `queue_monitor` table: one row per job attempt, as the Job Monitor lists them.
#[model(table = "queue_monitor")]
pub struct QueueMonitor {
    pub id: i64,
    pub job_id: String,
    pub name: Option<String>,
    pub queue: Option<String>,
    pub batch_id: Option<String>,
    pub batch_name: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub failed: bool,
    pub attempt: i16,
    pub progress: i16,
    pub exception_message: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl QueueMonitor {
    /// `status`: failed, else succeeded once finished, else running.
    pub fn status(&self) -> &'static str {
        if self.failed {
            "failed"
        } else if self.finished_at.is_some() {
            "succeeded"
        } else {
            "running"
        }
    }

    /// `duration_ms`: from start to finish, once finished.
    pub fn duration_ms(&self) -> Option<i64> {
        let (started, finished) = (self.started_at?, self.finished_at?);
        Some(finished.duration_since(started).as_millis() as i64)
    }
}
