use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `episodes` table, limited to the columns the worker reads or writes. Queries
/// should exclude AIOStreams failover clones, as the editor's model scope does.
#[model]
pub struct Episode {
    pub id: i64,
    pub playlist_id: i64,
    pub series_id: Option<i64>,
    pub season_id: i64,
    pub user_id: Option<i64>,
    pub source_episode_id: Option<i64>,
    pub import_batch_no: String,
    pub season: Option<i32>,
    pub episode_num: Option<i32>,
    pub title: Option<String>,
    pub plot: Option<String>,
    pub cover: Option<String>,
    pub tmdb_id: Option<i32>,
    pub info: Option<Value>,
    pub url: Option<String>,
    pub container_extension: Option<String>,
    pub custom_sid: Option<String>,
    pub added: Option<String>,
    #[default]
    pub enabled: bool,
    pub aio_item_id: Option<String>,
    pub dvr_recording_id: Option<i64>,
    #[default]
    pub probe_enabled: bool,
    /// A plain `json` column: write it as PHP's `json_encode()` text (see `stream_probe`).
    pub stream_stats: Option<Value>,
    pub stream_stats_probed_at: Option<Timestamp>,
    pub stream_stats_inferred_from_id: Option<i64>,
    #[default]
    pub is_custom: bool,
    #[default]
    pub is_aio_failover_clone: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(EpisodePolicy for Episode);
