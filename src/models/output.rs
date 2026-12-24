//! What the public playlist outputs (M3U, HDHomeRun) read: the four playlist kinds a uuid can
//! name, their owners and logins, and the alias filters' bouquets and tags.

use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `playlists` table, as the outputs read it.
#[model(table = "playlists")]
pub struct OutputPlaylist {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub user_id: i64,
    pub m3u_enabled: bool,
    pub hdhr_enabled: bool,
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    pub xmltv_enabled: bool,
    pub dummy_epg: bool,
    /// A string column, read with `(int)`.
    pub dummy_epg_length: Option<String>,
    pub dummy_epg_days: Option<i16>,
    pub dummy_epg_category: bool,
    pub dummy_epg_fallback_order: Option<Value>,
    pub output_tvg_type: bool,
    pub disable_m3u_xtream_format: bool,
    pub disable_catchup: bool,
    pub include_series_in_m3u: Option<bool>,
    pub include_vod_in_m3u: Option<bool>,
    pub id_channel_by: Option<String>,
    pub auto_channel_increment: bool,
    pub channel_start: Option<i32>,
    pub force_channel_numbering: bool,
    pub sort_by_channel_number: bool,
    pub streams: Option<i32>,
    pub default_auth_mode: Option<String>,
    pub default_auth_password: Option<String>,
    pub is_network_playlist: bool,
    pub xtream: bool,
    pub xtream_config: Option<Value>,
    pub profiles_enabled: bool,
    pub profiles_redirect: bool,
    pub xapi_enabled: Option<bool>,
    pub internal_auth_secret: Option<String>,
    pub xtream_status: Option<Value>,
    pub aiostreams_integration_id: Option<i64>,
}

/// The editor's `custom_playlists` table, as the outputs read it.
#[model(table = "custom_playlists")]
pub struct OutputCustomPlaylist {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub user_id: i64,
    pub m3u_enabled: bool,
    pub hdhr_enabled: bool,
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    pub xmltv_enabled: bool,
    pub dummy_epg: bool,
    /// A string column, read with `(int)`.
    pub dummy_epg_length: Option<String>,
    pub dummy_epg_days: Option<i16>,
    pub dummy_epg_fallback_order: Option<Value>,
    pub output_tvg_type: bool,
    pub disable_m3u_xtream_format: bool,
    pub include_series_in_m3u: Option<bool>,
    pub include_vod_in_m3u: Option<bool>,
    pub id_channel_by: Option<String>,
    pub auto_channel_increment: bool,
    pub channel_start: Option<i32>,
    pub force_channel_numbering: bool,
    pub sort_by_channel_number: bool,
    pub streams: Option<i32>,
    pub default_auth_mode: Option<String>,
    pub default_auth_password: Option<String>,
    pub xapi_enabled: Option<bool>,
    pub internal_auth_secret: Option<String>,
    pub aiostreams_integration_id: Option<i64>,
    pub available_streams: i32,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `merged_playlists` table, as the outputs read it.
#[model(table = "merged_playlists")]
pub struct OutputMergedPlaylist {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub user_id: i64,
    pub m3u_enabled: bool,
    pub hdhr_enabled: bool,
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    pub xmltv_enabled: bool,
    pub dummy_epg: bool,
    /// A string column, read with `(int)`.
    pub dummy_epg_length: Option<String>,
    pub dummy_epg_days: Option<i16>,
    pub dummy_epg_fallback_order: Option<Value>,
    pub output_tvg_type: bool,
    pub disable_m3u_xtream_format: bool,
    pub include_series_in_m3u: Option<bool>,
    pub include_vod_in_m3u: Option<bool>,
    pub id_channel_by: Option<String>,
    pub auto_channel_increment: bool,
    pub channel_start: Option<i32>,
    pub force_channel_numbering: bool,
    pub sort_by_channel_number: bool,
    pub streams: Option<i32>,
    pub default_auth_mode: Option<String>,
    pub default_auth_password: Option<String>,
    pub xapi_enabled: Option<bool>,
    pub internal_auth_secret: Option<String>,
    pub aiostreams_integration_id: Option<i64>,
    pub available_streams: i32,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `playlist_aliases` table, as the outputs read it.
#[model(table = "playlist_aliases")]
pub struct OutputPlaylistAlias {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub m3u_enabled: bool,
    pub hdhr_enabled: bool,
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    pub xmltv_enabled: bool,
    pub streams: Option<i32>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub expires_at: Option<Timestamp>,
    pub xtream_config: Option<Value>,
    pub group_filter: Option<Value>,
    pub m3u_url_template: Option<String>,
    pub default_auth_mode: Option<String>,
    pub default_auth_password: Option<String>,
    pub xapi_enabled: Option<bool>,
    pub internal_auth_secret: Option<String>,
    pub xtream_status: Option<Value>,
}

/// A playlist's owner.
#[model(table = "users", morph = "App\\Models\\User")]
pub struct OutputUser {
    pub id: i64,
    pub name: String,
    pub is_admin: Option<bool>,
    pub permissions: Option<Value>,
    pub created_at: Option<Timestamp>,
}

impl laravel::auth::Authorizable for OutputUser {}

/// Sanctum's `HasApiTokens`: the API Tokens page creates a user's tokens through it.
impl laravel_sanctum::HasApiTokens for OutputUser {
    type Token = laravel_sanctum::PersonalAccessToken;
}

impl OutputUser {
    /// `$user->isAdmin() || $user->id === $owner`, most policies' rule.
    pub fn is_admin_or(&self, owner: impl Into<Option<i64>>) -> bool {
        self.is_admin.unwrap_or(false) || owner.into() == Some(self.id)
    }
}

/// A Playlist Auth (login) and the playlists it's assigned to (`authenticatables`).
#[model(table = "playlist_auths")]
pub struct PlaylistAuth {
    pub id: i64,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub user_id: Option<i64>,
    pub username: String,
    pub password: String,
    pub expires_at: Option<Timestamp>,
    pub dvr_enabled: Option<bool>,
    pub dvr_max_concurrent_recordings: Option<i16>,
    pub dvr_storage_quota_gb: Option<i32>,
    pub max_connections: Option<i32>,
    pub stop_oldest_on_limit: Option<bool>,
    pub auto_approve_requests: Option<bool>,
    pub request_enabled: Option<bool>,
    pub aiostreams_enabled: Option<bool>,
    pub proxy_enabled: Option<bool>,
    pub proxy_profile_access: Option<String>,
    pub proxy_stream_profile_ids: Option<Value>,
    pub library_publishing_enabled: Option<bool>,
    pub tv_client_profile_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// A bouquet: an alias attached to it allows or blocks its group selections.
#[model(table = "bouquets")]
pub struct Bouquet {
    pub id: i64,
    pub user_id: Option<i64>,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub name: String,
    pub kind: Option<String>,
    pub group_selections: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl crate::models::Keyed for Bouquet {
    fn key(&self) -> i64 {
        self.id
    }
}

/// A Spatie tag (custom playlist groups and categories).
#[model(table = "tags")]
pub struct Tag {
    pub id: i64,
    pub name: Value,
    pub r#type: Option<String>,
    pub order_column: Option<i32>,
}

owner_policy!(CustomPlaylistPolicy for OutputCustomPlaylist);
