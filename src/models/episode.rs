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
    pub aio_resolution_status: Option<String>,
    pub aio_last_resolved_at: Option<Timestamp>,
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

impl Episode {
    /// `upcomingInSeries()`: the enabled episodes after this one in the same series, in
    /// playback order, or `None` when the episode has no series.
    pub fn upcoming_in_series(&self) -> Option<laravel::db::Builder<Self>> {
        let series_id = self.series_id?;
        let base = Self::query()
            .filter(Self::series_id.eq(series_id) & Self::enabled.eq(true) & Self::is_aio_failover_clone.eq(false));
        let query = match self.season {
            None => base.filter(Self::season.gt(0)),
            Some(season) => match self.episode_num {
                Some(number) => {
                    base.filter((Self::season.eq(season) & Self::episode_num.gt(number)) | Self::season.gt(season))
                }
                // `episode_num > null` matches nothing
                None => base.filter(Self::season.gt(season)),
            },
        };
        Some(
            query
                .order_by(Self::season.asc())
                .order_by(Self::episode_num.asc())
                .order_by(Self::id.asc()),
        )
    }
}
