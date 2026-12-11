use laravel::model::{BelongsTo, HasMany, model};
use laravel::numeric::Decimal;
use laravel::time::Timestamp;
use serde_json::Value;

use crate::models::{ChannelFailover, Playlist};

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
    /// A sub-channel's minor number (`5.1` is channel 5, minor 1).
    pub channel_minor: Option<i16>,
    pub lang: Option<String>,
    pub country: Option<String>,
    #[default]
    pub enable_proxy: bool,
    pub enabled: Option<bool>,
    pub new: Option<bool>,
    pub is_vod: Option<bool>,
    pub is_custom: Option<bool>,
    pub import_batch_no: Option<String>,
    pub is_aio_failover_clone: bool,
    /// Text in the table; the editor casts it to an integer.
    pub year: Option<String>,
    pub rating: Option<String>,
    pub rating_5based: Option<f64>,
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
    pub catchup_source: Option<String>,
    pub catchup_channel_id: Option<i64>,
    pub station_id: Option<String>,
    pub stream_type: Option<String>,
    pub proxy_options: Option<Value>,
    pub edition: Option<String>,
    pub container_extension: Option<String>,
    pub stream_file_setting_id: Option<i64>,
    pub sync_location: Option<String>,
    pub sync_settings: Option<Value>,
    pub can_merge: Option<bool>,
    pub aio_integration_id: Option<i64>,
    pub aio_item_id: Option<String>,
    pub aio_type: Option<String>,
    pub aio_resolution_status: Option<String>,
    pub aio_last_resolved_at: Option<Timestamp>,
    pub aio_match_profile_id: Option<i64>,
    pub last_scrubber_live: Option<bool>,
    pub last_scrubbed_at: Option<Timestamp>,
    pub probe_enabled: bool,
    pub stream_stats: Option<Value>,
    pub stream_stats_probed_at: Option<Timestamp>,
    pub last_metadata_fetch: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub playlist: BelongsTo<Option<Playlist>>,
    /// Its failover channels (`failovers()`).
    #[has_many(foreign_key = "channel_id")]
    pub failovers: HasMany<ChannelFailover>,
}

owner_policy!(ChannelPolicy for Channel);

/// A key's value in a JSON bag, when it's there and not null (`$bag['key'] ?? ...`).
fn lookup(bag: &Option<Value>, key: &str) -> Option<Value> {
    bag.as_ref()?.get(key).filter(|value| !value.is_null()).cloned()
}

impl Channel {
    /// `getTmdbId()`: the column, then the provider's info and movie data, as an int.
    pub fn movie_tmdb_id(&self) -> Option<i64> {
        self.tmdb_id
            .clone()
            .map(Value::String)
            .or_else(|| lookup(&self.info, "tmdb_id"))
            .or_else(|| lookup(&self.info, "tmdb"))
            .or_else(|| lookup(&self.movie_data, "tmdb_id"))
            .or_else(|| lookup(&self.movie_data, "tmdb"))
            .map(|id| crate::support::json::int(&id))
    }

    /// `getImdbId()`: the column, then the provider's info and movie data, as they are.
    pub fn movie_imdb_id(&self) -> Option<Value> {
        self.imdb_id
            .clone()
            .map(Value::String)
            .or_else(|| lookup(&self.info, "imdb_id"))
            .or_else(|| lookup(&self.info, "imdb"))
            .or_else(|| lookup(&self.movie_data, "imdb_id"))
            .or_else(|| lookup(&self.movie_data, "imdb"))
    }
}
