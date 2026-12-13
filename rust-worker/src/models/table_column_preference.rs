use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `table_column_preferences` table: a user's columns for one table, kept across
/// sessions. The new UI keys its tables `ui:` by page and table (the old panel's keys were
/// Filament's own hashes, which it doesn't read).
#[model(table = "table_column_preferences")]
pub struct TableColumnPreference {
    pub id: i64,
    pub user_id: i64,
    pub table_key: String,
    pub value: Value,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
