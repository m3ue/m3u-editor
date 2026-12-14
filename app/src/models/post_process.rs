use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `post_processes` table: an email, webhook or local script run after a
/// playlist or EPG event.
#[model]
pub struct PostProcess {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub user_id: i64,
    pub event: String,
    pub metadata: Value,
    pub conditions: Option<Value>,
}

/// The editor's `post_process_logs` table: one row per run.
#[model]
pub struct PostProcessLog {
    pub id: i64,
    pub post_process_id: i64,
    pub name: String,
    #[column("type")]
    pub kind: String,
    pub status: String,
    pub message: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
