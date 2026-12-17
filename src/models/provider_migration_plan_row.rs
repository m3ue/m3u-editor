use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `provider_migration_plan_rows`: a Migrate Provider preview's source channels
/// and the replacement each was matched to, as its review table shows them.
#[model]
pub struct ProviderMigrationPlanRow {
    pub id: i64,
    pub session_key: Uuid,
    pub user_id: i64,
    pub source_playlist_id: i64,
    pub target_playlist_id: i64,
    pub source_channel_id: i64,
    pub source_name: Option<String>,
    pub source_stream_id: Option<String>,
    pub source_group: Option<String>,
    pub custom_playlist_names: Option<Value>,
    pub suggested_target_channel_id: Option<i64>,
    pub matched_target_channel_id: Option<i64>,
    pub matched_target_name: Option<String>,
    pub matched_target_stream_id: Option<String>,
    pub match_pass: Option<String>,
    #[default]
    pub bucket: String,
    pub candidate_target_channel_ids: Option<Value>,
    #[default]
    pub include: bool,
    pub epg_channel_id: Option<i64>,
    #[default]
    pub epg_status: String,
    #[default]
    pub epg_confirmed: bool,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
