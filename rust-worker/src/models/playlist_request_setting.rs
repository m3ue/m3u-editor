use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `playlist_request_settings` table: whether guests of a playlist (or custom or
/// merged playlist) may request content.
#[model]
pub struct PlaylistRequestSetting {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub user_id: i64,
    pub enabled: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
