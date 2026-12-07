use laravel::model::model;
use laravel::str::Uuid;

/// The editor's `provider_migration_plan_rows`: a Migrate Provider preview's source channels
/// and the replacement each was matched to, limited to what applying the preview reads.
#[model]
pub struct ProviderMigrationPlanRow {
    pub id: i64,
    pub session_key: Uuid,
    pub source_channel_id: i64,
    pub matched_target_channel_id: Option<i64>,
    pub include: bool,
    pub epg_channel_id: Option<i64>,
    pub epg_confirmed: bool,
}
