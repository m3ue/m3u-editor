use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `media_source_matches` table: a playlist channel or episode matched to its
/// media server copy.
#[model(table = "media_source_matches")]
pub struct MediaSourceMatch {
    pub id: i64,
    pub playlist_id: i64,
    pub media_server_integration_id: i64,
    pub channel_id: Option<i64>,
    pub media_channel_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub media_episode_id: Option<i64>,
    pub match_key: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `media_server_integrations` table, limited to the columns the worker reads.
#[model(table = "media_server_integrations")]
pub struct MediaServerIntegration {
    pub id: i64,
    pub user_id: i64,
    #[column("type")]
    pub kind: String,
    pub enabled: bool,
    pub playlist_id: Option<i64>,
}
