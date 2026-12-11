use laravel::model::{HasMany, model};
use laravel::time::Timestamp;
use serde_json::Value;

use crate::models::{Channel, Group, Series};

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
    #[default]
    pub auto_sync: bool,
    #[default]
    pub sync_interval: String,
    #[default]
    pub xtream: bool,
    pub xtream_config: Option<Value>,
    pub xtream_status: Option<Value>,
    #[default]
    pub enable_proxy: bool,
    #[default]
    pub available_streams: i32,
    pub source_type: Option<String>,
    pub uploads: Option<String>,
    #[default]
    pub profiles_enabled: bool,
    #[default]
    pub is_network_playlist: bool,
    #[default]
    pub short_urls_enabled: bool,
    pub short_urls: Option<Value>,
    #[default]
    pub backup_before_sync: bool,
    #[default]
    pub auto_resync_on_failure: bool,
    #[default]
    pub auto_resync_retries: i16,
    #[default]
    pub default_auth_mode: String,
    pub default_auth_password: Option<String>,
    pub internal_auth_secret: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[has_many]
    pub groups: HasMany<Group>,
    #[has_many]
    pub series: HasMany<Series>,
    #[has_many(filter = Series::enabled.eq(true))]
    pub enabled_series: HasMany<Series>,
    #[has_many(filter = Channel::is_vod.eq(false))]
    pub live_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_vod.eq(false) & Channel::enabled.eq(true))]
    pub enabled_live_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_vod.eq(true))]
    pub vod_channels: HasMany<Channel>,
    #[has_many(filter = Channel::is_vod.eq(true) & Channel::enabled.eq(true))]
    pub enabled_vod_channels: HasMany<Channel>,
}

owner_policy!(PlaylistPolicy for Playlist);
