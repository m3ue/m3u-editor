use laravel::model::model;
use laravel::time::Timestamp;

/// An AED (Advanced EPG Dummy) profile, as the AED Profiles pages and the forms that pick one
/// read it. The extraction reads its own copy (`epg::aed`).
#[model]
pub struct AedProfile {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub title_regex: Option<String>,
    pub time_regex: Option<String>,
    pub time_format: Option<String>,
    pub source_timezone: String,
    pub date_regex: Option<String>,
    pub date_format: Option<String>,
    pub team_delimiter: Option<String>,
    pub logo_url: Option<String>,
    pub event_duration_minutes: i16,
    pub output_timezone: String,
    pub title_format: String,
    pub description_format: Option<String>,
    pub no_event_format: Option<String>,
    pub pre_event_format: Option<String>,
    pub post_event_format: Option<String>,
    pub category: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub r#override: bool,
    pub dummy_epg_days: Option<i16>,
    pub sports_matching: bool,
    pub sports_league_ids: Option<serde_json::Value>,
    pub sports_title_format: Option<String>,
    pub sports_event_duration_minutes: Option<i16>,
}

impl AedProfile {
    /// The user's profiles as select options, by name.
    pub async fn choices(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
        Ok(Self::query()
            .filter(Self::user_id.eq(user_id))
            .order_by(Self::name.asc())
            .get()
            .await?
            .into_iter()
            .map(|profile| (profile.id.to_string(), profile.name))
            .collect())
    }

    /// Whether the profile is the user's.
    pub async fn owned_by(id: i64, user_id: i64) -> laravel::Result<bool> {
        Ok(Self::query()
            .filter(Self::id.eq(id) & Self::user_id.eq(user_id))
            .count()
            .await?
            > 0)
    }
}
