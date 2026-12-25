use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `plugin_install_reviews` table: a plugin's archive an admin reviews before it's
/// installed (`App\Models\PluginInstallReview`).
#[model(table = "plugin_install_reviews")]
pub struct PluginInstallReview {
    pub id: i64,
    pub plugin_id: Option<String>,
    pub plugin_name: Option<String>,
    pub plugin_version: Option<String>,
    pub api_version: Option<String>,
    /// `uploaded_archive` or `github_release`.
    pub source_type: String,
    /// The repository a release was downloaded from.
    pub source_origin: Option<String>,
    /// The release's `tag`, `html_url` and whether it's a `prerelease`.
    pub source_metadata: Option<Value>,
    pub archive_filename: Option<String>,
    pub archive_path: Option<String>,
    pub archive_sha256: Option<String>,
    /// `review_ready`, `approved` (being installed), `installed` or `discarded`.
    pub status: String,
    pub validation_status: String,
    pub validation_errors: Option<Value>,
    pub manifest_snapshot: Option<Value>,
    pub extension_plugin_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl PluginInstallReview {
    pub fn tag(&self) -> Option<String> {
        self.metadata("tag")
    }

    pub fn release_url(&self) -> Option<String> {
        self.metadata("html_url")
            .filter(|url| url.starts_with("https://github.com/"))
    }

    fn metadata(&self, key: &str) -> Option<String> {
        self.source_metadata.as_ref()?.get(key)?.as_str().map(str::to_owned)
    }

    pub fn is_waiting(&self) -> bool {
        self.status == "review_ready"
    }
}
