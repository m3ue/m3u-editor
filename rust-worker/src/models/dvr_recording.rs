use laravel::model::model;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;

/// The editor's `dvr_recordings` table, limited to the columns the worker reads or writes.
/// `scheduled_start` and `actual_end` are `timestamp with time zone`; `file_missing_since`
/// is a plain `timestamp` holding the UTC wall-clock time the editor's `UtcDateTime` cast
/// writes (its offset dropped by the column).
#[model]
pub struct DvrRecording {
    pub id: i64,
    pub dvr_setting_id: i64,
    pub dvr_recording_rule_id: Option<i64>,
    pub status: String,
    pub title: Option<String>,
    pub scheduled_start: Timestamp,
    pub actual_end: Option<Timestamp>,
    pub file_path: Option<String>,
    pub file_size_bytes: Option<i64>,
    pub series_key: Option<String>,
    pub file_missing_since: Option<DateTime>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `dvr_settings` table, limited to the retention policy columns.
#[model]
pub struct DvrSetting {
    pub id: i64,
    pub user_id: i64,
    pub enabled: bool,
    pub storage_disk: String,
    pub global_disk_quota_gb: Option<i32>,
    pub retention_days: Option<i16>,
}

/// The editor's `dvr_recording_rules` table, limited to the keep-last policy columns.
#[model]
pub struct DvrRecordingRule {
    pub id: i64,
    pub dvr_setting_id: i64,
    pub keep_last: Option<i16>,
    pub series_key: Option<String>,
}
