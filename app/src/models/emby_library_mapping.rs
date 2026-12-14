use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `emby_library_mappings` table: a source (a VOD group, a series category, a
/// custom playlist group, a dynamic group, or everything) published into an Emby library by
/// the M3U Editor companion plugin. Its timestamps are wall-clock times in the app timezone.
#[model]
pub struct EmbyLibraryMapping {
    pub id: i64,
    pub uuid: Uuid,
    pub media_server_integration_id: i64,
    pub user_id: i64,
    pub enabled: bool,
    pub source_kind: String,
    pub source_identifier: String,
    pub source_label: String,
    pub target_library_id: Option<String>,
    pub target_library_name: String,
    pub collection_type: String,
    pub output_path: String,
    pub is_managed: bool,
    pub options: Value,
    pub last_planned_revision: Option<String>,
    pub last_applied_revision: Option<String>,
    pub last_success_at: Option<Timestamp>,
    pub status: String,
    pub status_summary: Option<String>,
    pub error_summary: Option<String>,
    pub library_create_requested_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// An Emby integration as the companion plugin's publisher sees it (`media_server_integrations`).
#[model(table = "media_server_integrations")]
pub struct PublishingIntegration {
    pub id: i64,
    pub user_id: i64,
    #[column("type")]
    pub kind: String,
    pub enabled: bool,
    pub emby_managed_setup_root: Option<String>,
    /// A plain `json` column, written as PHP's `json_encode()` text.
    pub emby_publisher_writable_paths: Option<Value>,
    pub emby_publisher_capabilities_updated_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// An Emby integration's managed setup (`EmbyManagedSetupService`) and the libraries its
/// mappings may publish into.
#[model(table = "media_server_integrations")]
pub struct ManagedSetup {
    pub id: i64,
    pub user_id: i64,
    #[column("type")]
    pub kind: String,
    pub auth_method: String,
    pub available_libraries: Option<laravel::db::Json<Value>>,
    pub emby_managed_setup_root: Option<String>,
    pub emby_managed_setup_binding_id: Option<i64>,
    pub emby_managed_setup_capability_version: Option<i16>,
    pub emby_managed_setup_contract_version: Option<i16>,
    /// A plain `json` column, written as PHP's `json_encode()` text.
    pub emby_publisher_writable_paths: Option<Value>,
}
