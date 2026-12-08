use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `playlists` table, limited to the columns the worker reads or writes.
#[model]
pub struct Playlist {
    pub id: i64,
    pub uuid: String,
    pub user_id: Option<i64>,
    pub name: String,
    pub url: Option<String>,
    pub status: String,
    pub sync_time: Option<f64>,
    pub channels: i32,
    pub synced: Option<Timestamp>,
    pub errors: Option<String>,
    pub auto_merge_config: Option<Value>,
    pub auto_sync_to_custom_config: Option<Value>,
    pub progress: f64,
    pub vod_progress: f64,
    pub series_progress: f64,
    pub preserve_vod_metadata: bool,
    pub prefer_media_server_sources: bool,
    pub reclassify_vod_groups_to_tmdb_genres: bool,
    pub reclassify_series_categories_to_tmdb_genres: bool,
    pub processing: Option<Value>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(PlaylistPolicy for Playlist);
