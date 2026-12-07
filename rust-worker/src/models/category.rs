use laravel::model::model;
use laravel::numeric::Decimal;
use laravel::time::Timestamp;

/// The editor's `categories` table, limited to the columns the worker reads or writes.
#[model(table = "categories")]
pub struct Category {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub name_internal: Option<String>,
    pub enabled: Option<bool>,
    pub stream_file_setting_id: Option<i64>,
    pub source_category_id: Option<i32>,
    pub import_batch_no: Option<String>,
    #[default]
    pub sort_order: Decimal,
    #[default]
    pub is_merged: bool,
    pub parent_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(CategoryPolicy for Category);
