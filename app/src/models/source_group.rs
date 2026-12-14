use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `source_groups` table: every group name a provider listed for a playlist.
#[model(table = "source_groups")]
pub struct SourceGroup {
    pub id: i64,
    pub name: String,
    pub playlist_id: i64,
    pub source_group_id: Option<i64>,
    #[column("type")]
    pub kind: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
