use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `channel_failovers` table: a master channel's ordered failover channels.
#[model]
pub struct ChannelFailover {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: i64,
    pub channel_failover_id: i64,
    pub sort: Option<i32>,
    /// The playlist whose auto-merge made the link, until it's edited by hand.
    pub auto_merge_playlist_id: Option<i64>,
    /// Made before links had an owner, by hand or not, until an auto-merge makes it too or it's
    /// edited by hand.
    #[default]
    pub origin_unknown: bool,
    /// An auto-merge's regex pattern matched the channels.
    #[default]
    pub regex_matched: bool,
    /// When its owner was last told it needs a review.
    pub review_notified_at: Option<Timestamp>,
    pub metadata: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl ChannelFailover {
    /// An older link with metadata came through the API or AIOStreams.
    pub(crate) fn can_adopt(&self) -> bool {
        self.origin_unknown && self.auto_merge_playlist_id.is_none() && self.metadata.is_none()
    }
}
