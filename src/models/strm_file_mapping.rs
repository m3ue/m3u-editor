use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `strm_file_mappings` table: one tracked `.strm` file per channel or episode and
/// sync location (`syncable_type` holds the PHP model class).
#[model(table = "strm_file_mappings")]
pub struct StrmFileMapping {
    pub id: i64,
    pub syncable_type: String,
    pub syncable_id: i64,
    pub sync_location: String,
    pub current_path: String,
    pub current_url: Option<String>,
    /// A plain `json` column: write it as PHP's `json_encode()` text (see `strm_sync`).
    pub path_options: Option<Value>,
    pub nfo_hash: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
