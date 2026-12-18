use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `dynamic_groups` table: a playlist's Dynamic Groups (TMDB) rule materialized
/// as a virtual VOD group or series category (`crate::media::dynamic_groups`), its members in
/// `dynamic_group_items`.
#[model]
pub struct DynamicGroup {
    pub id: i64,
    pub playlist_id: i64,
    pub user_id: i64,
    #[column("type")]
    pub kind: String,
    pub source: String,
    pub name: String,
    pub tmdb_params: Option<Value>,
    pub sort_order: i32,
    pub enabled: bool,
    pub last_synced_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl DynamicGroup {
    /// `ruleIdentity()` of the row: its type, source and trimmed name.
    pub fn identity(&self) -> (&str, &str, &str) {
        (&self.kind, &self.source, self.name.trim())
    }
}
