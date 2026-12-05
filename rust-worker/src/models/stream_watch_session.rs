use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `stream_watch_sessions` table (Proxy > Watch History): one player connection
/// the proxy served. Its timestamps hold the editor's wall clock (`app_time`), and
/// `media_info` and `metadata` are plain `json` columns: write them as PHP's `json_encode()`
/// text (see `proxy::history`).
#[model]
pub struct StreamWatchSession {
    pub id: i64,
    pub user_id: i64,
    pub playlist_auth_id: Option<i64>,
    pub playlist_viewer_id: Option<i64>,
    pub playlist_type: Option<String>,
    pub playlist_id: Option<i64>,
    pub content_type: String,
    pub channel_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub series_id: Option<i64>,
    pub title: Option<String>,
    pub programme_title: Option<String>,
    pub proxy_stream_id: String,
    pub proxy_client_id: String,
    pub started_at: Timestamp,
    pub last_seen_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub duration_seconds: Option<i32>,
    pub bytes_served: Option<i64>,
    pub end_reason: Option<String>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
