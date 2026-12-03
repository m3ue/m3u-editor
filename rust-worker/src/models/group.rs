use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `groups` table (soft-deleted rows have `deleted_at`), limited to the columns
/// the worker reads or writes.
#[model]
pub struct Group {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub name_internal: Option<String>,
    #[column("type")]
    pub kind: Option<String>,
    pub enabled: Option<bool>,
    pub stream_file_setting_id: Option<i64>,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
