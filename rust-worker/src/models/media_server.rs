use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `channels` table as a media server sync writes a movie: its own struct (not
/// `Channel`) because the sync sets `created_at`, which the import's `Channel` leaves out on
/// purpose. Queries must exclude failover clones, as the model's scope does.
#[model(table = "channels")]
pub struct MediaServerChannel {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub source_id: Option<String>,
    pub uuid: Option<String>,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
    pub logo: Option<String>,
    pub logo_internal: Option<String>,
    pub group: Option<String>,
    pub group_internal: Option<String>,
    pub group_id: Option<i64>,
    pub stream_profile_id: Option<i64>,
    pub enabled: Option<bool>,
    pub is_vod: Option<bool>,
    pub is_custom: Option<bool>,
    pub container_extension: Option<String>,
    pub import_batch_no: Option<String>,
    pub year: Option<String>,
    pub rating: Option<String>,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub source_added_at: Option<Timestamp>,
    pub last_metadata_fetch: Option<Timestamp>,
    pub info: Option<Value>,
    #[default]
    pub is_aio_failover_clone: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `media_server_integrations` table, limited to the sync progress columns.
#[model(table = "media_server_integrations")]
pub struct MediaServerSyncProgress {
    pub id: i64,
    pub progress: Option<i32>,
    pub movie_progress: Option<i32>,
    pub series_progress: Option<i32>,
    pub total_movies: Option<i32>,
    pub total_series: Option<i32>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `media_server_integrations` table, limited to what an AIOStreams sync writes
/// once it read the manifest.
#[model(table = "media_server_integrations")]
pub struct MediaServerConnection {
    pub id: i64,
    pub status: Option<String>,
    pub progress: Option<i32>,
    pub movie_progress: Option<i32>,
    pub series_progress: Option<i32>,
    pub last_synced_at: Option<Timestamp>,
    pub aiostreams_catalogs: Option<Value>,
    pub aiostreams_logo: Option<String>,
    pub aiostreams_selected_catalog_ids: Option<Value>,
    pub aiostreams_meta_id_prefixes: Option<Value>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `media_server_integrations` table, limited to what `SyncMediaServer` reads
/// to start a sync and to finish it.
#[model(table = "media_server_integrations")]
pub struct MediaServerSyncSettings {
    pub id: i64,
    pub name: String,
    #[column("type")]
    pub kind: String,
    pub host: Option<String>,
    pub port: Option<i32>,
    pub api_key: Option<String>,
    pub ssl: bool,
    pub enabled: bool,
    pub genre_handling: String,
    pub import_movies: bool,
    pub import_series: bool,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub status: String,
    pub progress: i32,
    pub movie_progress: i32,
    pub series_progress: i32,
    pub available_libraries: Option<Value>,
    pub selected_library_ids: Option<Value>,
    pub local_media_paths: Option<Value>,
    pub scan_recursive: bool,
    pub video_extensions: Option<Value>,
    pub auto_fetch_metadata: bool,
    pub webdav_username: Option<String>,
    pub webdav_password: Option<String>,
    pub webdav_base_path: Option<String>,
    pub skip_ssl_verify: bool,
    pub use_torrent_parser: bool,
    pub manifest_url: Option<String>,
    pub aiostreams_enable_all_catalogs: bool,
    pub aiostreams_selected_catalog_ids: Option<Value>,
}
