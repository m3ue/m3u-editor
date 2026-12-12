use laravel::model::model;
use laravel::time::Timestamp;

/// The editor's `assets` table: the files the Assets page lists (cached logos, uploads and
/// the placeholder images), indexed by `crate::media::assets`.
#[model]
pub struct Asset {
    pub id: i64,
    pub disk: String,
    pub path: String,
    pub source: String,
    pub name: String,
    pub extension: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub is_image: bool,
    pub last_modified_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
