use laravel::model::model;
use laravel::numeric::Decimal;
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
    #[default]
    pub custom: bool,
    pub stream_profile_id: Option<i64>,
    pub source_group_id: Option<i64>,
    pub import_batch_no: Option<String>,
    #[default]
    pub new: bool,
    #[default]
    pub sort_order: Decimal,
    pub stream_file_setting_id: Option<i64>,
    #[default]
    pub is_merged: bool,
    pub parent_id: Option<i64>,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(GroupPolicy for Group);
