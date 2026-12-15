use laravel::model::model;
use laravel::time::Timestamp;
use serde_json::Value;

/// The editor's `extension_plugins` table: a plugin found on disk, its manifest as last read,
/// its settings, and whether an admin trusts and enabled it (`App\Models\Plugin`).
#[model(table = "extension_plugins")]
pub struct ExtensionPlugin {
    pub id: i64,
    pub plugin_id: String,
    pub name: String,
    pub version: Option<String>,
    pub api_version: Option<String>,
    pub description: Option<String>,
    pub entrypoint: Option<String>,
    pub class_name: Option<String>,
    pub capabilities: Option<Value>,
    pub hooks: Option<Value>,
    pub actions: Option<Value>,
    pub settings_schema: Option<Value>,
    pub settings: Option<Value>,
    pub source_type: String,
    pub path: Option<String>,
    pub available: bool,
    pub enabled: bool,
    pub validation_status: String,
    pub validation_errors: Option<Value>,
    pub last_discovered_at: Option<Timestamp>,
    pub last_validated_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub data_ownership: Option<Value>,
    pub installation_status: String,
    pub permissions: Option<Value>,
    pub schema_definition: Option<Value>,
    pub trust_state: String,
    pub trust_reason: Option<String>,
    pub trusted_at: Option<Timestamp>,
    pub trusted_by_user_id: Option<i64>,
    pub blocked_at: Option<Timestamp>,
    pub blocked_by_user_id: Option<i64>,
    pub integrity_status: String,
    pub manifest_hash: Option<String>,
    pub entrypoint_hash: Option<String>,
    pub plugin_hash: Option<String>,
    pub trusted_hashes: Option<Value>,
    pub integrity_verified_at: Option<Timestamp>,
    pub repository: Option<String>,
    pub api_endpoints: Option<Value>,
    /// The newest compatible release the update check found (`v`-less).
    pub latest_version: Option<String>,
    pub latest_release_url: Option<String>,
    pub latest_release_sha256: Option<String>,
    /// The release's tag and page.
    pub latest_release_metadata: Option<Value>,
    pub update_check_enabled: bool,
    pub last_update_check_at: Option<Timestamp>,
}

/// A JSON list column's strings (`hooks`, `permissions`, `capabilities`).
fn strings(value: &Option<Value>) -> Vec<String> {
    value
        .as_ref()
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl ExtensionPlugin {
    pub fn hook_names(&self) -> Vec<String> {
        strings(&self.hooks)
    }

    pub fn permission_names(&self) -> Vec<String> {
        strings(&self.permissions)
    }

    pub fn capability_names(&self) -> Vec<String> {
        strings(&self.capabilities)
    }

    /// The manifest's actions.
    pub fn action_definitions(&self) -> Vec<Value> {
        self.actions
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// One of the manifest's actions, by id.
    pub fn action(&self, id: &str) -> Option<Value> {
        self.action_definitions()
            .into_iter()
            .find(|action| action.get("id").and_then(Value::as_str) == Some(id))
    }

    /// The manifest's settings fields.
    pub fn settings_fields(&self) -> Vec<Value> {
        self.settings_schema
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    pub fn is_installed(&self) -> bool {
        self.installation_status == "installed"
    }

    pub fn is_trusted(&self) -> bool {
        self.trust_state == "trusted"
    }

    /// `hasUpdateAvailable()`: the update check found a release newer than the installed one.
    pub fn has_update_available(&self) -> bool {
        match (&self.latest_version, &self.version) {
            (Some(latest), Some(installed)) => crate::support::update_check::version_compare(latest, installed).is_gt(),
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// Everything `ExecutePluginInvocation` checks before running it.
    pub fn can_run(&self) -> bool {
        self.enabled
            && self.is_installed()
            && self.available
            && self.validation_status == "valid"
            && self.is_trusted()
            && self.integrity_status == "verified"
    }
}

/// The editor's `extension_plugin_runs` table: one action or hook invocation and its outcome.
#[model(table = "extension_plugin_runs")]
pub struct ExtensionPluginRun {
    pub id: i64,
    pub extension_plugin_id: i64,
    pub user_id: Option<i64>,
    pub trigger: String,
    pub invocation_type: String,
    pub action: Option<String>,
    pub hook: Option<String>,
    pub dry_run: bool,
    pub status: String,
    pub payload: Option<Value>,
    pub result: Option<Value>,
    pub summary: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub progress: i16,
    pub progress_message: Option<String>,
    pub run_state: Option<Value>,
    pub last_heartbeat_at: Option<Timestamp>,
    pub cancel_requested: bool,
    pub cancel_requested_at: Option<Timestamp>,
    pub cancelled_at: Option<Timestamp>,
    pub stale_at: Option<Timestamp>,
}

/// The editor's `extension_plugin_run_logs` table: a run's log lines.
#[model(table = "extension_plugin_run_logs")]
pub struct ExtensionPluginRunLog {
    pub id: i64,
    pub extension_plugin_run_id: i64,
    pub level: String,
    pub message: String,
    pub context: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
