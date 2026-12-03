use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `source_categories` table: every series category a provider listed.
#[model(table = "source_categories")]
pub struct SourceCategory {
    pub id: i64,
    pub name: String,
    pub playlist_id: i64,
    pub source_category_id: i64,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
