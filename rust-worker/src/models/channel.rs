use laravel::model::model;
use laravel::numeric::Decimal;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `channels` table, limited to the columns the worker reads or writes. Like the
/// editor's `Channel` model, queries should exclude AIOStreams failover clones
/// (`ExcludeAioFailoverClonesScope`): filter `is_aio_failover_clone` false. Timestamps hold the
/// editor's wall clock: write them with `app_time::now()`.
#[model]
pub struct Channel {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub group_id: Option<i64>,
    pub group: Option<String>,
    pub group_internal: Option<String>,
    pub title: Option<String>,
    pub title_custom: Option<String>,
    pub name: Option<String>,
    pub name_custom: Option<String>,
    pub logo: Option<String>,
    pub logo_internal: Option<String>,
    pub logo_type: Option<String>,
    pub epg_map_enabled: bool,
    pub aed_profile_id: Option<i64>,
    pub shift: Option<i32>,
    pub tvg_shift: Option<String>,
    pub tvg_type: Option<String>,
    pub stream_profile_id: Option<i64>,
    pub epg_channel_id: Option<i64>,
    /// The channel number.
    pub channel: Option<i32>,
    pub enabled: Option<bool>,
    pub new: Option<bool>,
    pub is_vod: Option<bool>,
    pub is_custom: Option<bool>,
    pub import_batch_no: Option<String>,
    pub is_aio_failover_clone: bool,
    /// Text in the table; the editor casts it to an integer.
    pub year: Option<String>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub info: Option<Value>,
    pub movie_data: Option<Value>,
    pub dvr_recording_id: Option<i64>,
    pub source_id: Option<String>,
    pub stream_id: Option<String>,
    pub stream_id_custom: Option<String>,
    pub url: Option<String>,
    pub url_custom: Option<String>,
    pub sort: Option<Decimal>,
    pub catchup: Option<String>,
    pub edition: Option<String>,
    pub container_extension: Option<String>,
    pub stream_file_setting_id: Option<i64>,
    pub sync_location: Option<String>,
    pub sync_settings: Option<Value>,
    pub can_merge: Option<bool>,
    pub aio_integration_id: Option<i64>,
    pub last_scrubber_live: Option<bool>,
    pub last_scrubbed_at: Option<Timestamp>,
    pub probe_enabled: bool,
    pub stream_stats: Option<Value>,
    pub stream_stats_probed_at: Option<Timestamp>,
    pub last_metadata_fetch: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

owner_policy!(ChannelPolicy for Channel);
