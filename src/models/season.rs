use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `seasons` table, limited to the columns the worker reads or writes.
#[model]
pub struct Season {
    pub id: i64,
    pub user_id: Option<i64>,
    pub playlist_id: i64,
    pub series_id: Option<i64>,
    pub category_id: Option<i64>,
    pub season_number: Option<i32>,
    pub name: String,
    #[default]
    pub new: bool,
    pub source_season_id: Option<i64>,
    pub episode_count: Option<i32>,
    pub import_batch_no: String,
    pub cover: Option<String>,
    pub cover_big: Option<String>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
