use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's existing `epg_programmes` table (the DVR scheduler's guide rows). Times hold
/// the app timezone's wall clock, like the editor writes them.
#[model]
pub struct EpgProgramme {
    pub id: i64,
    pub epg_id: i64,
    pub epg_channel_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub start_time: Timestamp,
    pub end_time: Option<Timestamp>,
    pub episode_num: Option<String>,
    pub season: Option<i16>,
    pub episode: Option<i16>,
    #[default]
    pub is_new: bool,
    pub icon: Option<String>,
    pub rating: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    #[default]
    pub previously_shown: bool,
    #[default]
    pub premiere: bool,
}
