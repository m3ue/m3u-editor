use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `channel_scrubbers` table, limited to the columns the worker reads or writes.
#[model]
pub struct ChannelScrubber {
    pub id: i64,
    pub uuid: Option<String>,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub recurring: bool,
    pub status: String,
    pub progress: f64,
    pub processing: bool,
    pub dead_count: i64,
    pub updated_at: Option<Timestamp>,
}

impl crate::models::Keyed for ChannelScrubber {
    fn key(&self) -> i64 {
        self.id
    }
}

/// The editor's `channel_scrubber_logs` table: one row per scrubber run.
#[model]
pub struct ChannelScrubberLog {
    pub id: i64,
    pub disabled_count: i64,
    pub live_count: i64,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `channel_scrubber_log_channels` table: the dead channels a run found.
#[model]
pub struct ChannelScrubberLogChannel {
    pub id: i64,
    pub channel_scrubber_log_id: i64,
    pub channel_id: Option<i64>,
    pub title: String,
    pub url: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
