use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `sync_runs` table: one playlist sync and the phases it runs, limited to the
/// columns the worker writes.
#[model]
pub struct SyncRun {
    pub id: i64,
    pub playlist_id: i64,
    pub status: String,
    pub finished_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
