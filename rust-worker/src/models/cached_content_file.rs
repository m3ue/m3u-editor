use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The editor's `cached_content_files` table, limited to the columns a download and a
/// dynamic group's auto-cache read and write. Its timestamps are `timestamp(0) without time zone` in the editor's timezone.
#[model]
pub struct CachedContentFile {
    pub id: i64,
    pub uuid: Uuid,
    pub user_id: Option<i64>,
    pub playlist_id: Option<i64>,
    /// The cached item's class (`App\Models\Channel` or `App\Models\Episode`).
    pub cacheable_type: String,
    pub cacheable_id: i64,
    /// `movie` or `episode`.
    pub content_type: String,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub content_fingerprint: String,
    pub title: Option<String>,
    pub quality: Option<String>,
    /// What releases an automatic copy: `dynamic_group` or `playback_prefetch` (`None` for a
    /// manual one, kept until deleted).
    pub managed_by: Option<String>,
    pub arr_integration_id: Option<i64>,
    pub arr_requested_at: Option<Timestamp>,
    /// `provider`, `manual` or `arr`.
    pub source: String,
    pub status: String,
    pub disk: Option<String>,
    pub file_path: Option<String>,
    pub file_size_bytes: Option<i64>,
    pub bytes_downloaded: Option<i64>,
    pub bytes_expected: Option<i64>,
    pub bytes_per_second: Option<i64>,
    pub last_progress_at: Option<Timestamp>,
    pub last_verified_at: Option<Timestamp>,
    pub last_failed_at: Option<Timestamp>,
    pub last_error_message: Option<String>,
    pub failure_count: i32,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub last_played_at: Option<Timestamp>,
}
