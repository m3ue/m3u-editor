use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;

/// The editor's `networks` table, limited to the columns the schedule generator and the
/// panel's Generate Schedule read or write. Its `timestamp without time zone` columns are civil date-times, the editor's
/// wall-clock time, so they bind and compare as PHP's formatted Carbon values do. The
/// model timestamps must be `Timestamp`s, written shifted as `app_time` does.
#[model]
pub struct Network {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub network_playlist_id: Option<i64>,
    pub schedule_type: String,
    pub loop_content: bool,
    pub schedule_window_days: i16,
    pub schedule_generated_at: Option<DateTime>,
    pub broadcast_started_at: Option<DateTime>,
    pub broadcast_pid: Option<i32>,
    pub updated_at: Option<Timestamp>,
}

impl Network {
    /// `isBroadcasting()`: started, with a process.
    pub fn is_broadcasting(&self) -> bool {
        self.broadcast_started_at.is_some() && self.broadcast_pid.is_some()
    }
}

impl crate::models::Keyed for Network {
    fn key(&self) -> i64 {
        self.id
    }
}

/// The editor's `network_content` table: a network's rotation and pinned items.
#[model(table = "network_content")]
pub struct NetworkContent {
    pub id: i64,
    pub network_id: i64,
    pub contentable_type: String,
    pub contentable_id: i64,
    pub sort_order: i32,
    pub weight: i32,
    pub pin_day_of_week: Option<String>,
    pub pin_time_of_day: Option<String>,
    pub chain_id: Option<i64>,
    pub preferred_audio_track: Option<String>,
    pub preferred_subtitle_track: Option<String>,
}

/// The editor's `network_programmes` table: a network's generated schedule.
#[model]
pub struct NetworkProgramme {
    pub id: i64,
    pub network_id: i64,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub start_time: DateTime,
    pub end_time: DateTime,
    pub duration_seconds: i32,
    pub contentable_type: String,
    pub contentable_id: i64,
    pub sort_order: i32,
    pub pinned_start_time: Option<DateTime>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The editor's `networks` table with the broadcast columns `NetworkBroadcastService` reads.
/// Like `Network`, its `timestamp without time zone` columns are the editor's wall-clock time.
#[model(table = "networks")]
pub struct BroadcastNetwork {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub enabled: bool,
    pub uuid: Option<Uuid>,
    pub media_server_integration_id: Option<i64>,
    pub broadcast_enabled: bool,
    pub segment_duration: i16,
    pub hls_list_size: i16,
    pub video_bitrate: Option<i32>,
    pub audio_bitrate: i16,
    pub video_resolution: Option<String>,
    pub broadcast_started_at: Option<DateTime>,
    pub broadcast_pid: Option<i32>,
    pub broadcast_programme_id: Option<i64>,
    pub broadcast_initial_offset_seconds: Option<i32>,
    pub broadcast_requested: bool,
    pub broadcast_scheduled_start: Option<DateTime>,
    pub broadcast_schedule_enabled: bool,
    pub broadcast_error: Option<String>,
    pub broadcast_segment_sequence: i64,
    pub broadcast_discontinuity_sequence: i32,
    pub transcode_mode: String,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub transcode_preset: Option<String>,
    pub hwaccel: Option<String>,
    pub broadcast_fail_count: i32,
    pub broadcast_last_failed_at: Option<DateTime>,
    pub broadcast_last_exit_code: Option<i16>,
    pub broadcast_restart_locked: bool,
    pub broadcast_transcode_session_id: Option<String>,
    pub broadcast_boot_recovery_until: Option<DateTime>,
    pub broadcast_on_demand: bool,
    pub broadcast_last_connection_at: Option<DateTime>,
    pub preferred_audio_track: Option<String>,
    pub preferred_subtitle_track: Option<String>,
}

impl BroadcastNetwork {
    /// `isBroadcasting()`: started, with a process.
    pub fn is_broadcasting(&self) -> bool {
        self.broadcast_started_at.is_some() && self.broadcast_pid.is_some()
    }

    /// The `uuid` as the proxy's broadcast routes take it (empty when unset, as PHP
    /// interpolates null).
    pub fn uuid_string(&self) -> String {
        self.uuid.map(|uuid| uuid.to_string()).unwrap_or_default()
    }

    /// `isOnDemandBroadcast()`.
    pub fn is_on_demand(&self) -> bool {
        self.broadcast_enabled && self.broadcast_on_demand
    }
}
