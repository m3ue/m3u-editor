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
    pub user_id: i64,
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
    pub error_message: Option<String>,
    pub updated_at: Option<Timestamp>,
}

impl crate::models::Keyed for DvrRecording {
    fn key(&self) -> i64 {
        self.id
    }
}

/// The editor's `dvr_settings` table: its owner, retention policy and scheduling defaults.
#[model]
pub struct DvrSetting {
    pub id: i64,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub enabled: bool,
    pub storage_disk: String,
    pub global_disk_quota_gb: Option<i32>,
    pub retention_days: Option<i16>,
    pub max_concurrent_recordings: i16,
    pub default_start_early_seconds: i16,
    pub default_end_late_seconds: i16,
    pub use_proxy: bool,
    pub default_series_mode: Option<String>,
    pub default_series_keep_last: Option<i16>,
    pub sports_dedup_days: Option<i16>,
    #[default]
    pub dvr_output_format: String,
    #[default]
    pub transcode_recordings: bool,
    #[default]
    pub enable_metadata_enrichment: bool,
    #[default]
    pub generate_nfo_files: bool,
    #[default]
    pub enable_comskip: bool,
    #[default]
    pub include_disabled_channels: bool,
}

/// `DvrSeriesMode`: how a series rule picks episodes, with its label.
pub const DVR_SERIES_MODES: [(&str, &str); 3] = [
    ("all", "All Episodes"),
    ("new_flag", "New Episodes Only"),
    ("unique_se", "Unique Episodes (S/E)"),
];

/// The editor's `dvr_recording_rules` table. `created_at` and `updated_at` are plain
/// `timestamp` columns holding the app timezone's wall clock (read here as UTC);
/// `manual_start` and `manual_end` are `timestamp with time zone`.
#[model]
#[derive(PartialEq)]
pub struct DvrRecordingRule {
    pub id: i64,
    pub user_id: Option<i64>,
    pub dvr_setting_id: i64,
    pub playlist_auth_id: Option<i64>,
    pub r#type: String,
    pub programme_id: Option<String>,
    pub series_title: Option<String>,
    pub channel_id: Option<i64>,
    pub epg_channel_id: Option<i64>,
    pub source_channel_id: Option<i64>,
    pub new_only: bool,
    pub priority: i16,
    pub start_early_seconds: Option<i32>,
    pub end_late_seconds: Option<i32>,
    pub keep_last: Option<i16>,
    pub enabled: bool,
    pub manual_start: Option<Timestamp>,
    pub manual_end: Option<Timestamp>,
    pub series_key: Option<String>,
    pub normalized_title: Option<String>,
    pub series_mode: String,
    pub match_mode: String,
    pub tmdb_id: Option<String>,
    pub enable_comskip: Option<bool>,
    pub sports_dedup_days: Option<i16>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
