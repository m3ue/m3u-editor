//! A plugin's `plugin.json` and its checks (`PluginManifestLoader` and `PluginValidator`), for
//! JavaScript plugins: the manifest keeps the PHP plugins' shape, with a `.js` entrypoint in
//! place of the PHP class.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use serde_json::Value;

/// The plugin API this host offers. A minor version adds to it, so a manifest's `api_version`
/// must share its major version and ask for no later a minor.
pub const API_VERSION: &str = "2.1.0";

/// A version's major and minor (`2` is `2.0`).
fn version_parts(version: &str) -> (Option<u32>, u32) {
    let mut parts = version.trim().trim_start_matches(['v', 'V']).split('.');
    let major = parts.next().and_then(|part| part.parse().ok());
    (major, parts.next().and_then(|part| part.parse().ok()).unwrap_or(0))
}

/// Whether a manifest's `api_version` is for this plugin API at all: the same major version.
pub fn same_api(version: &str) -> bool {
    version_parts(version).0 == version_parts(API_VERSION).0
}

/// Whether a manifest's `api_version` is one this host runs.
pub fn api_compatible(version: &str) -> bool {
    same_api(version) && version_parts(version).1 <= version_parts(API_VERSION).1
}

/// `config('plugins.capabilities')`.
pub const CAPABILITIES: &[&str] = &[
    "channel_processor",
    "epg_processor",
    "epg_cache_enrichment",
    "stream_analysis",
    "scheduled",
    "api_endpoints",
];

/// The capabilities this host doesn't run yet, refused so a plugin isn't trusted for them.
const UNSUPPORTED_CAPABILITIES: &[&str] = &["api_endpoints"];

/// `config('plugins.hooks')`, with what each fires after.
pub const HOOKS: &[(&str, &str)] = &[
    ("playlist.synced", "After a playlist finishes syncing"),
    ("epg.synced", "After EPG data finishes syncing"),
    ("epg.cache.generated", "After EPG cache XML files are rebuilt"),
    ("before.epg.map", "Before EPG mapping runs"),
    ("after.epg.map", "After EPG mapping runs"),
    ("before.epg.output.generate", "Before EPG output generation"),
    ("after.epg.output.generate", "After EPG output generation"),
    ("channels.probed", "After a probe a plugin asked for finishes"),
];

/// `config('plugins.permissions')`, with what each allows.
pub const PERMISSIONS: &[(&str, &str)] = &[
    ("db_read", "Read plugin-relevant database records"),
    ("db_write", "Write plugin-relevant database records"),
    (
        "live_policy",
        "Select a live primary, manage backups and hold or release live channels",
    ),
    ("plugin_state", "Keep its own saved state for each user"),
    ("schema_manage", "Ask the host to create or remove plugin-owned schema"),
    ("filesystem_read", "Read plugin-owned files from storage"),
    ("filesystem_write", "Write plugin-owned files to storage"),
    ("network_egress", "Call external services or remote APIs"),
    ("queue_jobs", "Run actions, hooks, or schedules through background jobs"),
    ("hook_subscriptions", "Receive host lifecycle hook invocations"),
    ("scheduled_runs", "Run scheduled plugin actions"),
    ("api_endpoints", "Expose HTTP endpoints that any Xtream login can call"),
    (
        "playlist_jobs",
        "Run a playlist's saved EPG maps and channel scrubbers, and probe selected live channels",
    ),
    (
        "tmdb",
        "Look up titles on TMDB with the editor's API key, without seeing the key",
    ),
    ("yt_dlp", "Look up YouTube videos and channels with yt-dlp"),
];

/// The settings and action field types this host draws (`config('plugins.field_types')`,
/// without `table_select`, which needs plugin-owned tables).
pub const FIELD_TYPES: &[&str] = &[
    "section",
    "boolean",
    "number",
    "text",
    "textarea",
    "tags",
    "select",
    "model_select",
    "cron",
];

/// The models a `model_select` field may pick from, all scoped to the user's own records.
pub const SELECTABLE_MODELS: &[(&str, &str)] = &[
    ("App\\Models\\Playlist", "playlists"),
    ("App\\Models\\CustomPlaylist", "custom_playlists"),
    ("App\\Models\\MergedPlaylist", "merged_playlists"),
    ("App\\Models\\Epg", "epgs"),
    ("App\\Models\\Group", "groups"),
    ("App\\Models\\StreamProfile", "stream_profiles"),
];

/// The table a `model_select` field's model reads.
pub fn model_table(model: &str) -> Option<&'static str> {
    SELECTABLE_MODELS
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, table)| *table)
}

/// The longest a field kept in a column of its own may be.
const MAX_FIELD_LENGTH: usize = 255;

/// A manifest read from disk, with its checks' errors (`PluginValidationResult`).
#[derive(Clone, Debug, Default)]
pub struct Checked {
    /// The manifest's JSON, when it parsed.
    pub data: Value,
    pub plugin_id: Option<String>,
    pub errors: Vec<String>,
}

impl Checked {
    pub fn valid(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn string(&self, key: &str) -> Option<String> {
        self.data.get(key).and_then(Value::as_str).map(str::to_owned)
    }

    /// A field as its column holds it: a field too long for it is one of the `errors`, but the
    /// plugin is still recorded, to show them.
    pub fn column(&self, key: &str) -> Option<String> {
        self.string(key)
            .map(|text| text.chars().filter(|c| *c != '\0').take(MAX_FIELD_LENGTH).collect())
    }

    pub fn list(&self, key: &str) -> Value {
        self.data
            .get(key)
            .filter(|value| value.is_array())
            .cloned()
            .unwrap_or(Value::Array(Vec::new()))
    }
}

fn names(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// A plugin's id, which names its folders too.
pub fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// `PluginValidator::validatePath()`: reads `plugin.json` in `path` and checks it.
pub fn check(path: &Path) -> Checked {
    let mut checked = Checked::default();
    let manifest_path = path.join("plugin.json");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        checked.errors.push("Missing plugin.json manifest.".to_owned());
        return checked;
    };
    let data: Value = match serde_json::from_str(&raw) {
        Ok(data @ Value::Object(_)) => data,
        Ok(_) => {
            checked.errors.push("plugin.json must hold an object.".to_owned());
            return checked;
        }
        Err(error) => {
            checked.errors.push(format!("plugin.json is not valid JSON: {error}"));
            return checked;
        }
    };
    checked.data = data;
    let errors = &mut checked.errors;
    let data = &checked.data;

    for key in ["id", "name", "version", "api_version", "entrypoint"] {
        if data
            .get(key)
            .and_then(Value::as_str)
            .is_none_or(|value| value.trim().is_empty())
        {
            errors.push(format!("Missing required manifest field [{key}]"));
        }
    }
    for key in ["name", "version", "api_version", "entrypoint", "repository"] {
        let length = data
            .get(key)
            .and_then(Value::as_str)
            .map_or(0, |text| text.chars().count());
        if length > MAX_FIELD_LENGTH {
            errors.push(format!(
                "Manifest field [{key}] is longer than {MAX_FIELD_LENGTH} characters."
            ));
        }
    }
    if let Some(id) = data.get("id").and_then(Value::as_str) {
        if valid_id(id) {
            checked.plugin_id = Some(id.to_owned());
        } else {
            errors
                .push("Manifest field [id] must be 1-64 lowercase letters, digits, hyphens or underscores.".to_owned());
        }
    }
    if let Some(version) = data.get("api_version").and_then(Value::as_str)
        && !api_compatible(version)
    {
        errors.push(if same_api(version) {
            format!("Plugin api_version [{version}] needs a newer M3U Editor: this one runs plugin API {API_VERSION}.")
        } else {
            format!(
                "Plugin api_version [{version}] does not match the host plugin API version [{API_VERSION}]. PHP plugins (api_version 1) need porting to JavaScript."
            )
        });
    }
    if let Some(repository) = data.get("repository").and_then(Value::as_str) {
        let parts: Vec<&str> = repository.split('/').collect();
        if parts.len() != 2 || parts.iter().any(|part| part.is_empty()) {
            errors.push("Manifest field [repository] must be in \"owner/repo\" format.".to_owned());
        }
    }

    let capabilities = names(data.get("capabilities"));
    for capability in &capabilities {
        if !CAPABILITIES.contains(&capability.as_str()) {
            errors.push(format!("Unknown capability [{capability}]"));
        } else if UNSUPPORTED_CAPABILITIES.contains(&capability.as_str()) {
            errors.push(format!(
                "Capability [{capability}] isn't supported by this version of M3U Editor yet."
            ));
        }
    }
    let hooks = names(data.get("hooks"));
    for hook in &hooks {
        if !HOOKS.iter().any(|(name, _)| name == hook) {
            errors.push(format!("Unknown hook [{hook}]"));
        }
    }
    let permissions = names(data.get("permissions"));
    for permission in &permissions {
        if !PERMISSIONS.iter().any(|(name, _)| name == permission) {
            errors.push(format!("Unknown permission [{permission}]"));
        }
    }
    let has = |permission: &str| permissions.iter().any(|held| held == permission);
    let actions = data
        .get("actions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if (!hooks.is_empty() || !actions.is_empty()) && !has("queue_jobs") {
        errors.push("Plugins that queue actions, hooks, or schedules must declare [queue_jobs].".to_owned());
    }
    if !hooks.is_empty() && !has("hook_subscriptions") {
        errors.push("Plugins declaring hooks must declare [hook_subscriptions].".to_owned());
    }
    let tables = data
        .pointer("/schema/tables")
        .and_then(Value::as_array)
        .is_some_and(|tables| !tables.is_empty());
    if tables {
        errors.push(
            "Plugin-owned database tables ([schema.tables]) aren't supported by this version of M3U Editor yet."
                .to_owned(),
        );
    }
    if data
        .get("api_endpoints")
        .and_then(Value::as_array)
        .is_some_and(|endpoints| !endpoints.is_empty())
    {
        errors.push(
            "Plugin API endpoints ([api_endpoints]) aren't supported by this version of M3U Editor yet.".to_owned(),
        );
    }

    let mut action_ids = BTreeSet::new();
    for (index, action) in actions.iter().enumerate() {
        let Some(id) = action.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            errors.push("Action missing required field [id]".to_owned());
            continue;
        };
        if !action_ids.insert(id.to_owned()) {
            errors.push(format!("Duplicate action id [{id}]"));
        }
        check_fields(&format!("actions.{index}.fields"), action.get("fields"), errors);
    }
    check_fields("settings", data.get("settings"), errors);
    check_schedules(data, &capabilities, &action_ids, errors);
    if capabilities.iter().any(|capability| capability == "scheduled") && !has("scheduled_runs") {
        errors.push("Plugins with the [scheduled] capability must declare [scheduled_runs].".to_owned());
    }

    match data.get("entrypoint").and_then(Value::as_str) {
        Some(entrypoint) if !entrypoint.ends_with(".js") && !entrypoint.ends_with(".mjs") => {
            errors.push(format!(
                "Entrypoint [{entrypoint}] must be a JavaScript file (.js). PHP plugins need porting to JavaScript."
            ));
        }
        Some(entrypoint) if !inside(entrypoint) => {
            errors.push(format!(
                "Entrypoint [{entrypoint}] must stay inside the plugin's directory."
            ));
        }
        Some(entrypoint) if !path.join(entrypoint).is_file() => {
            errors.push(format!("Missing entrypoint file [{entrypoint}]"));
        }
        _ => {}
    }
    checked
}

/// The `schedules` a `scheduled` plugin declares (`ScheduledPluginInterface::scheduledActions()`,
/// as data the host reads, so nothing runs to ask): each queues one of the plugin's actions
/// when its `cron` (or the setting `cron_setting` names) is due, while the toggle
/// `enabled_setting` names is on.
fn check_schedules(data: &Value, capabilities: &[String], action_ids: &BTreeSet<String>, errors: &mut Vec<String>) {
    let scheduled = capabilities.iter().any(|capability| capability == "scheduled");
    let schedules = data
        .get("schedules")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if scheduled && schedules.is_empty() {
        errors.push("Plugins with the [scheduled] capability must list their [schedules].".to_owned());
    }
    if !scheduled && !schedules.is_empty() {
        errors.push("Plugins listing [schedules] must declare the [scheduled] capability.".to_owned());
    }
    let settings = setting_ids(data.get("settings"));
    for (index, schedule) in schedules.iter().enumerate() {
        match schedule.get("action").and_then(Value::as_str) {
            Some(action) if action_ids.contains(action) => {}
            Some(action) => errors.push(format!("schedules.{index} names an unknown action [{action}]")),
            None => errors.push(format!("schedules.{index} requires [action]")),
        }
        for key in ["enabled_setting", "cron_setting"] {
            if let Some(setting) = schedule.get(key).and_then(Value::as_str)
                && !settings.contains(setting)
            {
                errors.push(format!("schedules.{index}.{key} names an unknown setting [{setting}]"));
            }
        }
        let cron = schedule.get("cron").and_then(Value::as_str);
        if schedule.get("cron_setting").is_none() && cron.is_none() {
            errors.push(format!("schedules.{index} requires [cron] or [cron_setting]"));
        }
        if let Some(cron) = cron
            && cronexpr::parse_crontab(&format!("{} UTC", cron.trim())).is_err()
        {
            errors.push(format!("schedules.{index}.cron [{cron}] isn't a cron expression"));
        }
    }
}

/// Every settings field's id, sections' included.
fn setting_ids(fields: Option<&Value>) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for field in fields.and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = field.get("id").and_then(Value::as_str) {
            ids.insert(id.to_owned());
        }
        ids.extend(setting_ids(field.get("fields")));
    }
    ids
}

/// A relative path that doesn't climb out of its directory.
fn inside(relative: &str) -> bool {
    Path::new(relative)
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

/// `PluginValidator`'s field checks, for a list of settings or action fields.
fn check_fields(group: &str, fields: Option<&Value>, errors: &mut Vec<String>) {
    let Some(fields) = fields else {
        return;
    };
    let Some(fields) = fields.as_array() else {
        errors.push(format!("{group} must be a list"));
        return;
    };
    for field in fields {
        let Some(field) = field.as_object() else {
            errors.push(format!("{group} must only contain objects"));
            continue;
        };
        let kind = field.get("type").and_then(Value::as_str).unwrap_or("text");
        if kind == "section" {
            if field.get("label").and_then(Value::as_str).is_none() {
                errors.push(format!("{group} section fields require [label]"));
            }
            match field.get("fields").and_then(Value::as_array) {
                Some(nested) if !nested.is_empty() => check_fields(group, field.get("fields"), errors),
                _ => errors.push(format!("{group} section fields require non-empty [fields]")),
            }
            continue;
        }
        let Some(id) = field.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            errors.push(format!("{group} fields require [id]"));
            continue;
        };
        if !FIELD_TYPES.contains(&kind) {
            errors.push(format!("{group}.{id} uses unsupported type [{kind}]"));
            continue;
        }
        if field.get("label").and_then(Value::as_str).is_none() {
            errors.push(format!("{group}.{id} should define a human-friendly [label]"));
        }
        if kind == "select" {
            if field.contains_key("options_provider") {
                errors.push(format!(
                    "{group}.{id} [options_provider] isn't supported by this version of M3U Editor yet"
                ));
            } else if !field
                .get("options")
                .is_some_and(|options| options.is_object() || options.is_array())
            {
                errors.push(format!("{group}.{id} select fields require [options]"));
            }
        }
        if kind == "model_select" {
            match field.get("model").and_then(Value::as_str) {
                None => errors.push(format!("{group}.{id} model_select fields require [model]")),
                Some(model) if model_table(model).is_none() => errors.push(format!(
                    "{group}.{id} model_select model [{model}] isn't one a plugin may pick"
                )),
                Some(_) => {}
            }
        }
    }
}

/// `PluginIntegrityService::hashesForPlugin()`: SHA-256 of the manifest, the entrypoint, and
/// of every `.js` and `.json` file's hash by relative path, so any change to them shows.
pub struct Hashes {
    pub manifest: Option<String>,
    pub entrypoint: Option<String>,
    pub plugin: Option<String>,
}

pub fn hashes(path: &Path, entrypoint: Option<&str>) -> Hashes {
    use sha2::{Digest, Sha256};

    let hash_file = |file: &Path| {
        std::fs::read(file)
            .ok()
            .map(|bytes| hex::encode(Sha256::digest(&bytes)))
    };
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.path();
            if file
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('.'))
            {
                continue;
            }
            if file.is_dir() {
                pending.push(file);
            } else if matches!(
                file.extension().and_then(|ext| ext.to_str()),
                Some("js" | "mjs" | "json")
            ) && let (Ok(relative), Some(hash)) = (file.strip_prefix(path), hash_file(&file))
            {
                files.insert(relative.to_string_lossy().replace('\\', "/"), hash);
            }
        }
    }
    Hashes {
        manifest: hash_file(&path.join("plugin.json")),
        entrypoint: entrypoint
            .filter(|entry| inside(entry))
            .and_then(|entry| hash_file(&path.join(entry))),
        plugin: (!files.is_empty()).then(|| {
            let encoded = serde_json::to_string(&files).unwrap_or_default();
            hex::encode(Sha256::digest(encoded.as_bytes()))
        }),
    }
}
