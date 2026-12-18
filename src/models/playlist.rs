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
    pub import_prefs: Option<Value>,
    #[default]
    pub auto_merge_channels_enabled: bool,
    #[default]
    pub auto_merge_deactivate_failover: bool,
    pub url_find_replace_rules: Option<Value>,
    pub find_replace_rules: Option<Value>,
    pub channel_enable_rules: Option<Value>,
    pub sort_alpha_config: Option<Value>,
    #[default]
    pub enable_channels: bool,
    #[default]
    pub enable_vod_channels: bool,
    #[default]
    pub enable_series: bool,
    #[default]
    pub auto_probe_streams: bool,
    #[default]
    pub auto_probe_streams_only_unprobed: bool,
    #[default]
    pub auto_probe_streams_include_disabled: bool,
    #[default]
    pub auto_probe_vod_streams: bool,
    #[default]
    pub auto_probe_vod_streams_only_unprobed: bool,
    #[default]
    pub auto_probe_vod_streams_include_disabled: bool,
    #[default]
    pub auto_probe_vod_streams_retry_failed_days: i16,
    #[default]
    pub auto_probe_vod_streams_failure_threshold: i16,
    #[default]
    pub auto_probe_series_scope: String,
    #[default]
    pub probe_use_batching: bool,
    #[default]
    pub probe_timeout: i16,
    pub auto_fetch_series_metadata: Option<bool>,
    #[default]
    pub auto_sync_series_stream_files: bool,
    pub include_series_in_m3u: Option<bool>,
    #[default]
    pub preserve_series_metadata: bool,
    #[default]
    pub auto_fetch_vod_metadata: bool,
    #[default]
    pub auto_sync_vod_stream_files: bool,
    pub include_vod_in_m3u: Option<bool>,
    pub reclassify_vod_groups_to_tmdb_genres: bool,
    pub reclassify_series_categories_to_tmdb_genres: bool,
    pub dynamic_groups_config: Option<Value>,
    pub aiostreams_integration_id: Option<i64>,
    pub processing: Option<Value>,
    #[default]
    pub auto_sync: bool,
    #[default]
    pub sync_interval: String,
    #[default]
    pub xtream: bool,
    pub xtream_config: Option<Value>,
    pub xtream_fallback_urls: Option<Value>,
    pub xtream_status: Option<Value>,
    #[default]
    pub enable_proxy: bool,
    #[default]
    pub available_streams: i32,
    #[default]
    pub hdhr_enabled: bool,
    #[default]
    pub m3u_enabled: bool,
    #[default]
    pub xapi_enabled: bool,
    #[default]
    pub xmltv_enabled: bool,
    #[default]
    pub sync_logs_enabled: bool,
    #[default]
    pub auto_sort: bool,
    #[default]
    pub auto_sort_groups: bool,
    #[default]
    pub auto_sort_categories: bool,
    #[default]
    pub disable_catchup: bool,
    #[default]
    pub disable_m3u_xtream_format: bool,
    #[default]
    pub output_tvg_type: bool,
    #[default]
    pub auto_channel_increment: bool,
    #[default]
    pub force_channel_numbering: bool,
    #[default]
    pub channel_start: i32,
    #[default]
    pub sort_by_channel_number: bool,
    #[default]
    pub enable_logo_proxy: bool,
    #[default]
    pub streams: i32,
    pub server_timezone: Option<String>,
    pub strict_live_ts: Option<bool>,
    pub use_sticky_session: Option<bool>,
    pub stream_profile_id: Option<i64>,
    pub vod_stream_profile_id: Option<i64>,
    pub custom_headers: Option<Value>,
    #[default]
    pub share_cache_across_playlists: bool,
    pub cache_retention_mode: Option<String>,
    #[default]
    pub cache_prefetch_episodes: i16,
    #[default]
    pub cache_prefetch_keep_days: i16,
    #[default]
    pub dummy_epg: bool,
    #[default]
    pub id_channel_by: String,
    #[default]
    pub dummy_epg_category: bool,
    pub dummy_epg_length: Option<String>,
    #[default]
    pub dummy_epg_days: i16,
    pub dummy_epg_fallback_order: Option<Value>,
    pub source_type: Option<String>,
    pub uploads: Option<String>,
    pub user_agent: Option<String>,
    #[default]
    pub disable_ssl_verification: bool,
    #[default]
    pub profiles_enabled: bool,
    #[default]
    pub bypass_provider_limits: bool,
    #[default]
    pub enable_provider_affinity: bool,
    #[default]
    pub profiles_redirect: bool,
    #[default]
    pub profiles_redirect_poll_provider: bool,
    #[default]
    pub profiles_redirect_cache_seconds: i32,
    #[default]
    pub profiles_redirect_hold_seconds: i32,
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

impl Playlist {
    /// `getOrderedXtreamUrls()`: the primary Xtream URL, then the distinct fallbacks, each
    /// without a trailing slash.
    pub fn ordered_xtream_urls(&self) -> Vec<String> {
        let mut urls: Vec<String> = Vec::new();
        if let Some(primary) = self.config("url").filter(|url| crate::support::json::truthy(url)) {
            urls.push(
                crate::support::json::to_string(primary)
                    .trim_end_matches('/')
                    .to_owned(),
            );
        }
        for url in crate::playlist::output::items(self.xtream_fallback_urls.as_ref()) {
            let normalized = crate::support::json::to_string(&url).trim_end_matches('/').to_owned();
            if !normalized.is_empty() && !urls.contains(&normalized) {
                urls.push(normalized);
            }
        }
        urls
    }

    /// A key of `xtream_config`.
    pub fn config(&self, key: &str) -> Option<&Value> {
        self.xtream_config.as_ref()?.get(key)
    }

    /// The upload (`uploads`, cast to an array): its stored path.
    pub fn upload_path(&self) -> Option<String> {
        Self::decode_upload(self.uploads.as_deref())
    }

    /// An `uploads` column: cast to an array, so the path as JSON (or the first of a list),
    /// else a path written as is.
    pub fn decode_upload(uploads: Option<&str>) -> Option<String> {
        let uploads = uploads.filter(|uploads| !uploads.is_empty())?;
        match serde_json::from_str::<Value>(uploads) {
            Ok(Value::String(path)) => Some(path).filter(|path| !path.is_empty()),
            Ok(Value::Array(paths)) => paths.first().and_then(Value::as_str).map(str::to_owned),
            Ok(_) => None,
            Err(_) => Some(uploads.to_owned()),
        }
    }
}

owner_policy!(PlaylistPolicy for Playlist);

#[cfg(test)]
mod tests {
    use super::Playlist;

    #[test]
    fn decodes_an_upload_as_php_casts_it() {
        let decode = |uploads: Option<&str>| Playlist::decode_upload(uploads);
        assert_eq!(
            decode(Some(r#""playlist\/list.m3u""#)).as_deref(),
            Some("playlist/list.m3u")
        );
        assert_eq!(
            decode(Some(r#"["playlist/a.m3u","b.m3u"]"#)).as_deref(),
            Some("playlist/a.m3u")
        );
        assert_eq!(decode(Some("uploads/list.m3u")).as_deref(), Some("uploads/list.m3u"));
        assert_eq!(decode(Some("null")), None);
        assert_eq!(decode(Some("")), None);
        assert_eq!(decode(None), None);
    }
}
