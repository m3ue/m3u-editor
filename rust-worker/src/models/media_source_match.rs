use laravel::model::model;

/// The editor's `media_source_matches` table: a playlist channel or episode matched to its
/// media server copy, limited to the columns the worker reads.
#[model(table = "media_source_matches")]
pub struct MediaSourceMatch {
    pub id: i64,
    pub channel_id: Option<i64>,
    pub media_channel_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub media_episode_id: Option<i64>,
}
