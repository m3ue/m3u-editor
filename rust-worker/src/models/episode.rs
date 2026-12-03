use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `episodes` table, limited to the columns the worker reads or writes. Queries
/// should exclude AIOStreams failover clones, as the editor's model scope does.
#[model]
pub struct Episode {
    pub id: i64,
    pub series_id: Option<i64>,
    pub season: Option<i32>,
    pub episode_num: Option<i32>,
    pub title: Option<String>,
    pub plot: Option<String>,
    pub cover: Option<String>,
    pub tmdb_id: Option<i32>,
    pub info: Option<Value>,
    pub is_aio_failover_clone: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
