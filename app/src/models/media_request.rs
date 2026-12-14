use laravel::model::model;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::support::app_time;

/// The editor's `media_requests` table: a title a Playlist Auth asked a Radarr or Sonarr
/// integration for. Its timestamps are wall-clock times in the app timezone.
#[model]
pub struct MediaRequest {
    pub id: i64,
    pub playlist_auth_id: Option<i64>,
    pub arr_integration_id: i64,
    pub title: String,
    pub external_id: Option<String>,
    pub request_type: String,
    pub season_number: Option<i16>,
    pub episode_number: Option<i16>,
    pub payload: Value,
    #[default]
    pub status: String,
    pub notes: Option<String>,
    pub requested_at: Timestamp,
    pub reviewed_at: Option<Timestamp>,
    pub reviewed_by_user_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl MediaRequest {
    /// `ContentRequestService::formatRequest()`, with the integration's name.
    pub fn format(&self, integration_name: Option<&str>, timezone: &TimeZone) -> Value {
        let requested_at = app_time::from_wall_clock(self.requested_at, timezone)
            .to_zoned_datetime(timezone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        json!({
            "id": self.id,
            "type": self.request_type,
            "external_id": self.external_id,
            "title": self.title,
            "status": if self.status == "pending" { "pending_approval" } else { self.status.as_str() },
            "integration_id": self.arr_integration_id,
            "integration_name": integration_name,
            "season_number": self.season_number,
            "episode_number": self.episode_number,
            "requested_at": requested_at,
            "can_dismiss": self.is_dismissible(),
        })
    }

    /// Only finished requests can be dismissed.
    pub fn is_dismissible(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "rejected")
    }
}

/// The editor's `arr_queue_events` table: the last download event an Arr webhook reported for
/// a title.
#[model]
pub struct ArrQueueEvent {
    pub id: i64,
    pub arr_integration_id: i64,
    pub user_id: i64,
    pub download_id: Option<String>,
    pub external_id: Option<String>,
    pub title: String,
    pub event_type: String,
    pub status: String,
    pub quality: Option<String>,
    pub size: i64,
    pub progress: i16,
    pub last_event_at: Timestamp,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
