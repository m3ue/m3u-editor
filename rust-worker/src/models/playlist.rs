use laravel::model::model;
use serde_json::Value;

/// The editor's `playlists` table, limited to the columns the worker reads.
#[model]
pub struct Playlist {
    pub id: i64,
    pub user_id: Option<i64>,
    pub auto_merge_config: Option<Value>,
}
