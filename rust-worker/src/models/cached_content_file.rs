use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `cached_content_files` table, limited to the columns a download writes. Its
/// timestamps are `timestamp(0) without time zone` in the editor's timezone.
#[model]
pub struct CachedContentFile {
    pub id: i64,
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
    pub updated_at: Option<Timestamp>,
}
