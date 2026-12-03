use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `seasons` table, limited to the columns the worker reads or writes.
#[model]
pub struct Season {
    pub id: i64,
    pub series_id: Option<i64>,
    pub season_number: Option<i32>,
    pub cover: Option<String>,
    pub cover_big: Option<String>,
    pub metadata: Option<Value>,
    pub updated_at: Option<Timestamp>,
}
