use laravel::db::Json;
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

/// The editor's `media_server_integrations` table, limited to the columns the worker and the
/// UI read.
#[model(table = "media_server_integrations")]
pub struct MediaServerIntegration {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[column("type")]
    pub kind: String,
    pub host: Option<String>,
    pub port: i32,
    pub enabled: bool,
    pub playlist_id: Option<i64>,
    pub manifest_url: Option<String>,
    pub available_libraries: Option<Json<serde_json::Value>>,
    pub selected_library_ids: Option<Json<serde_json::Value>>,
    pub aiostreams_catalogs: Option<Json<serde_json::Value>>,
    pub aiostreams_enable_all_catalogs: bool,
    pub aiostreams_selected_catalog_ids: Option<Json<serde_json::Value>>,
    pub last_synced_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub status: String,
    pub progress: i32,
    pub movie_progress: i32,
    pub series_progress: i32,
    pub total_movies: i32,
    pub total_series: i32,
    pub sync_stats: Option<Json<serde_json::Value>>,
    pub api_key: Option<String>,
    pub ssl: bool,
    pub genre_handling: String,
    pub import_movies: bool,
    pub import_series: bool,
    pub auto_sync: bool,
    pub sync_interval: String,
    pub local_media_paths: Option<Json<serde_json::Value>>,
    pub metadata_source: String,
    pub scan_recursive: bool,
    pub video_extensions: Option<Json<serde_json::Value>>,
    pub auto_fetch_metadata: bool,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    pub webdav_base_path: Option<String>,
    pub skip_ssl_verify: bool,
    pub use_torrent_parser: bool,
    pub aiostreams_tmdb_enrich: bool,
    pub auth_method: String,
    pub server_username: Option<String>,
    pub server_user_id: Option<String>,
    pub aiostreams_movie_profile_id: Option<i64>,
    pub aiostreams_series_profile_id: Option<i64>,
}

impl MediaServerIntegration {
    /// `usesUserLogin()`: an Emby or Jellyfin server signed in as a server user.
    pub fn uses_user_login(&self) -> bool {
        matches!(self.kind.as_str(), "emby" | "jellyfin") && self.auth_method == "user"
    }
}

impl crate::models::Keyed for MediaServerIntegration {
    fn key(&self) -> i64 {
        self.id
    }
}
