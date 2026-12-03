use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `categories` table, limited to the columns the worker reads or writes.
#[model(table = "categories")]
pub struct Category {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub name_internal: Option<String>,
    pub stream_file_setting_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
