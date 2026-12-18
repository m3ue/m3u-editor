use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `playlist_sync_statuses` table: one row per playlist sync with its stats.
#[model(table = "playlist_sync_statuses")]
pub struct PlaylistSyncStatus {
    pub id: i64,
    pub name: String,
    pub user_id: i64,
    pub playlist_id: i64,
    pub sync_stats: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `playlist_sync_status_logs` table: a group, channel, series or category a sync
/// added or removed, with the row's `toJson()` as `meta`.
#[model(table = "playlist_sync_status_logs")]
pub struct PlaylistSyncStatusLog {
    pub id: i64,
    pub playlist_sync_status_id: i64,
    pub name: String,
    #[column("type")]
    pub kind: String,
    pub content_type: Option<String>,
    pub status: String,
    pub meta: Value,
    pub playlist_id: i64,
    pub user_id: i64,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
