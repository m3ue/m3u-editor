use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The editor's existing `epgs` table, limited to the columns the import and the panel's actions read or write.
#[model]
pub struct Epg {
    pub id: i64,
    pub uuid: Uuid,
    pub user_id: i64,
    pub name: String,
    pub url: Option<String>,
    pub channel_count: i32,
    pub is_cached: Option<bool>,
    pub is_merged: Option<bool>,
    pub programme_count: i32,
    pub cache_progress: f64,
    pub status: String,
    pub processing: bool,
    pub progress: f64,
    pub sd_progress: f64,
    pub resync_attempt: i16,
    pub auto_resync_on_failure: bool,
    pub auto_resync_retries: i16,
    pub synced: Option<Timestamp>,
    pub sync_time: Option<f64>,
    pub errors: Option<String>,
    pub source_type: Option<String>,
    pub sd_username: Option<String>,
    pub updated_at: Option<Timestamp>,
}

impl Epg {
    /// `isSchedulesDirectDisabled()`: a SchedulesDirect EPG while `SCHEDULES_DIRECT_ENABLED` is off.
    pub fn is_schedules_direct_disabled(&self) -> bool {
        self.source_type.as_deref() == Some("schedules_direct") && !crate::config::schedules_direct_enabled()
    }
}

owner_policy!(EpgPolicy for Epg);
