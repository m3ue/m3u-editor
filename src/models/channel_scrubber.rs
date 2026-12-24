use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `channel_scrubbers` table, limited to the columns the worker reads or writes.
#[model]
pub struct ChannelScrubber {
    pub id: i64,
    pub name: String,
    pub uuid: Option<String>,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub recurring: bool,
    pub status: String,
    pub progress: f64,
    pub processing: bool,
    pub include_vod: bool,
    pub scan_all: bool,
    /// Checks the channels in use: enabled ones, both sides of every failover, and those found
    /// dead since `recovery_reset_at` (their recovery retries).
    pub scan_failovers: bool,
    pub recovery_reset_at: Option<Timestamp>,
    pub check_method: String,
    /// The FFprobe checks save the stream stats they read.
    pub save_stream_stats: bool,
    pub use_batching: bool,
    pub probe_timeout: i16,
    pub disable_dead: bool,
    pub enable_live: bool,
    pub protect_failover_channels: bool,
    pub rebuild_failovers_after_scan: bool,
    pub channel_count: i64,
    pub dead_count: i64,
    pub sync_time: Option<f64>,
    pub last_run_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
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
    pub channel_scrubber_id: i64,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub status: String,
    pub channel_count: i64,
    pub dead_count: i64,
    pub disabled_count: i64,
    pub live_count: i64,
    pub runtime: Option<f64>,
    pub created_at: Option<Timestamp>,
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
