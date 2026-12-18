use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `series_failovers` table: a master series' ordered failover series.
#[model(table = "series_failovers")]
pub struct SeriesFailover {
    pub id: i64,
    pub user_id: i64,
    pub series_id: i64,
    pub series_failover_id: i64,
    pub sort: Option<i32>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `episode_failovers` table: a master episode's ordered failover episodes.
#[model(table = "episode_failovers")]
pub struct EpisodeFailover {
    pub id: i64,
    pub user_id: i64,
    pub episode_id: i64,
    pub episode_failover_id: i64,
    pub sort: Option<i32>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
