use laravel::model::model;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;

/// The editor's `networks` table, limited to the columns the schedule generator reads or
/// writes. Its `timestamp without time zone` columns are civil date-times, the editor's
/// wall-clock time, so they bind and compare as PHP's formatted Carbon values do. The
/// model timestamps must be `Timestamp`s, written shifted as `app_time` does.
#[model]
pub struct Network {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub schedule_type: String,
    pub loop_content: bool,
    pub schedule_window_days: i16,
    pub schedule_generated_at: Option<DateTime>,
    pub updated_at: Option<Timestamp>,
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
    pub pinned_start_time: Option<DateTime>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
