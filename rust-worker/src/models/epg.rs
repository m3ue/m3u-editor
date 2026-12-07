use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The editor's existing `epgs` table, limited to the columns the import reads or writes.
#[model]
pub struct Epg {
    pub id: i64,
    pub uuid: Uuid,
    pub user_id: i64,
    pub name: String,
    pub url: Option<String>,
    pub channel_count: i32,
    pub is_cached: Option<bool>,
    pub is_merged: Option<bool>,
    pub programme_count: i32,
    pub cache_progress: f64,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(EpgPolicy for Epg);
