//! `PluginManager`: finds plugins on disk, keeps their trust and integrity, resolves their
//! settings, and runs their actions and hooks as `extension_plugin_runs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use laravel::db::{self, Values, col};
use laravel::time::ToSpan;
use serde_json::{Map, Value, json};

use super::host::Host;
use super::manifest::{self, Checked};
use super::runtime::{self, Invocation, Outcome};
use crate::models::{ExtensionPlugin, ExtensionPluginRun, User};

/// How long an action or hook may run before it's stopped.
const RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// `pluginPaths()`'s roots: the bundled plugins, the installed ones, and in the `dev` install
/// mode the directories being worked on, each with where its plugins come from.
fn roots() -> Vec<(PathBuf, &'static str)> {
    let base = crate::support::version::base_path();
    let mut roots = vec![
        (base.join("plugins-bundled"), "bundled"),
        (base.join("plugins"), "local_directory"),
    ];
    for directory in crate::config::editor().plugin_dev_directories() {
        roots.push((PathBuf::from(directory), "local_dev"));
    }
    roots
}

/// The plugin directories under the roots: each holding a `plugin.json`.
fn plugin_paths() -> Vec<(PathBuf, &'static str)> {
    let mut paths = Vec::new();
    for (root, source) in roots() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("plugin.json").is_file())
            .collect();
        found.sort();
        paths.extend(found.into_iter().map(|path| (path, source)));
    }
    paths
}

fn json_column(value: &Value) -> laravel::db::Raw {
    let encoded = value.to_string();
    db::raw!("{encoded}::json")
}

/// The hashes a trust records, and what the files hash to now.
fn hash_snapshot(path: &Path, entrypoint: Option<&str>) -> Value {
    let hashes = manifest::hashes(path, entrypoint);
    json!({
        "manifest_hash": hashes.manifest,
        "entrypoint_hash": hashes.entrypoint,
        "plugin_hash": hashes.plugin,
    })
}

/// `determineSecurityState()`: the trust, integrity and enabled state a plugin's files leave it
/// in. Changed or missing files take a trusted plugin back to review, and only a trusted,
/// verified, valid plugin stays enabled.
fn security_state(
    existing: Option<&ExtensionPlugin>,
    checked: &Checked,
    current: &Value,
    available: bool,
) -> (String, Option<String>, String, bool) {
    let mut trust = existing.map_or_else(|| "pending_review".to_owned(), |plugin| plugin.trust_state.clone());
    let mut reason = existing.and_then(|plugin| plugin.trust_reason.clone());
    let mut enabled = existing.is_some_and(|plugin| plugin.enabled);
    let trusted = existing
        .and_then(|plugin| plugin.trusted_hashes.clone())
        .unwrap_or(Value::Null);
    let blank = |snapshot: &Value| {
        snapshot
            .as_object()
            .is_none_or(|hashes| hashes.values().all(Value::is_null))
    };

    let integrity = if !available || blank(current) {
        enabled = false;
        if trust != "blocked" {
            trust = "pending_review".to_owned();
            reason = Some("Plugin files are missing from disk and require review.".to_owned());
        }
        return (trust, reason, "missing".to_owned(), enabled);
    } else if blank(&trusted) {
        if trust != "blocked" {
            trust = "pending_review".to_owned();
        }
        reason = reason.or_else(|| Some("Plugin discovered and awaiting admin review.".to_owned()));
        "unknown"
    } else if &trusted == current {
        "verified"
    } else {
        enabled = false;
        if trust != "blocked" {
            trust = "pending_review".to_owned();
            reason = Some("Plugin files changed since they were last trusted.".to_owned());
        }
        "changed"
    };
    if !checked.valid() {
        enabled = false;
        if trust == "trusted" {
            trust = "pending_review".to_owned();
            reason = Some("Plugin validation no longer passes and requires review.".to_owned());
        }
    }
    if trust != "trusted" || integrity != "verified" {
        enabled = false;
    }
    (trust, reason, integrity.to_owned(), enabled)
}

/// The manifest's columns, as discovery and validation write them.
fn manifest_values(checked: &Checked, existing: Option<&ExtensionPlugin>, fallback_id: &str) -> Values {
    let data = &checked.data;
    let text = |key: &str| checked.column(key);
    Values::new()
        .set("name", text("name").unwrap_or_else(|| fallback_id.to_owned()))
        .set("version", text("version"))
        .set("api_version", text("api_version"))
        .set(
            "description",
            checked.string("description").map(|text| text.replace('\0', "")),
        )
        .set("entrypoint", text("entrypoint"))
        .set("class_name", Option::<String>::None)
        .set("capabilities", json_column(&checked.list("capabilities")))
        .set("hooks", json_column(&checked.list("hooks")))
        .set("actions", json_column(&checked.list("actions")))
        .set("api_endpoints", json_column(&checked.list("api_endpoints")))
        .set("permissions", json_column(&checked.list("permissions")))
        .set(
            "schema_definition",
            json_column(data.get("schema").unwrap_or(&json!({}))),
        )
        .set("settings_schema", json_column(&checked.list("settings")))
        .set(
            "data_ownership",
            json_column(data.get("data_ownership").unwrap_or(&json!({}))),
        )
        .set(
            "repository",
            // Updates keep coming from where the files were downloaded, whatever a manifest claims
            existing
                .filter(|plugin| matches!(plugin.source_type.as_str(), "official" | "github_release"))
                .and_then(|plugin| plugin.repository.clone())
                .or_else(|| text("repository"))
                .or_else(|| existing.and_then(|plugin| plugin.repository.clone())),
        )
        .set("validation_status", if checked.valid() { "valid" } else { "invalid" })
        .set("validation_errors", json_column(&json!(checked.errors)))
}

/// Records the plugin in `path` (a directory holding a `plugin.json`), found under a root of
/// `source`: new, or its manifest and file hashes refreshed.
pub async fn register(path: &Path, source: &str) -> laravel::Result<ExtensionPlugin> {
    let now = laravel::now();
    let checked = manifest::check(path);
    let folder = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("plugin")
        .to_owned();
    let plugin_id = checked.plugin_id.clone().unwrap_or_else(|| folder.clone());
    let existing = ExtensionPlugin::query()
        .filter(ExtensionPlugin::plugin_id.eq(&plugin_id))
        .first()
        .await?;
    // A plugin found again where the editor installed it keeps where it came from
    let source = match &existing {
        Some(plugin) if super::installs::is_managed(&plugin.source_type) && plugin.path.as_deref() == path.to_str() => {
            plugin.source_type.as_str()
        }
        _ => source,
    };
    let current = hash_snapshot(path, checked.string("entrypoint").as_deref());
    let (trust, reason, integrity, enabled) = security_state(existing.as_ref(), &checked, &current, true);
    let path_text = path.to_string_lossy().to_string();
    let values = manifest_values(&checked, existing.as_ref(), &plugin_id)
        .set("path", path_text.clone())
        .set("source_type", source)
        .set("available", true)
        .set("manifest_hash", current["manifest_hash"].as_str().map(str::to_owned))
        .set(
            "entrypoint_hash",
            current["entrypoint_hash"].as_str().map(str::to_owned),
        )
        .set("plugin_hash", current["plugin_hash"].as_str().map(str::to_owned))
        .set("trust_state", trust)
        .set("trust_reason", reason)
        .set("integrity_status", integrity.clone())
        .set("integrity_verified_at", (integrity == "verified").then(|| now.clone()))
        .set("enabled", enabled)
        .set("last_discovered_at", now.clone())
        .set("last_validated_at", now.clone())
        .set("updated_at", now.clone());
    match &existing {
        Some(plugin) => {
            db::table("extension_plugins")
                .filter(col("id").eq(plugin.id))
                .update(values)
                .await?;
        }
        None => {
            db::table("extension_plugins")
                .insert(
                    values
                        .set("plugin_id", plugin_id.clone())
                        .set("installation_status", "uninstalled")
                        .set("created_at", now.clone()),
                )
                .await?;
        }
    }
    ExtensionPlugin::query()
        .filter(ExtensionPlugin::plugin_id.eq(&plugin_id))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("plugin {plugin_id} wasn't recorded")))
}

/// A manifest built for another plugin API: a PHP plugin from before M3U Editor 1.0.
pub fn built_for_another_api(checked: &Checked) -> bool {
    checked
        .string("api_version")
        .is_some_and(|version| !manifest::same_api(&version))
}

/// Takes a record built for another plugin API out of use, so an upgraded install doesn't
/// list plugins that look ready but can't run. An official plugin goes back to installable,
/// so installing it fetches its release for this API (its settings kept); any other is
/// marked incompatible, disabled and left off the list.
pub async fn retire(plugin: &ExtensionPlugin) -> laravel::Result<()> {
    let now = laravel::now();
    let api = plugin.api_version.clone().unwrap_or_default();
    let values = match super::official::official(&plugin.plugin_id) {
        Some(listed) => Values::new()
            .set("path", Option::<String>::None)
            .set("source_type", "official")
            .set("repository", listed.repository)
            .set("name", listed.name)
            .set("description", listed.description)
            .set("version", Option::<String>::None)
            .set("api_version", Option::<String>::None)
            .set("entrypoint", Option::<String>::None)
            .set("available", false)
            .set("installation_status", "uninstalled")
            .set("validation_status", "pending")
            .set("validation_errors", json_column(&json!([])))
            .set("trust_state", "pending_review")
            .set(
                "trust_reason",
                format!("Built for plugin API {api}. Install the official release for this version of M3U Editor."),
            )
            .set("trusted_hashes", Option::<String>::None)
            .set("integrity_status", "unknown"),
        None => Values::new().set("installation_status", "incompatible").set(
            "trust_reason",
            format!(
                "Built for plugin API {api}, and this version of M3U Editor runs plugin API {}.",
                manifest::API_VERSION
            ),
        ),
    };
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(values.set("enabled", false).set("updated_at", now))
        .await?;
    Ok(())
}

/// Retires every record built for another plugin API (`retire`). Returns how many.
pub async fn retire_incompatible() -> laravel::Result<usize> {
    let plugins = ExtensionPlugin::query()
        .filter(col("api_version").is_not_null())
        .filter(ExtensionPlugin::installation_status.ne("incompatible"))
        .get()
        .await?;
    let mut retired = 0;
    for plugin in plugins {
        if plugin
            .api_version
            .as_deref()
            .is_some_and(|version| !manifest::same_api(version))
        {
            retire(&plugin).await?;
            retired += 1;
        }
    }
    Ok(retired)
}

/// `PluginManager::discover()`: records every plugin on disk, and marks the ones whose files
/// are gone. A new plugin starts uninstalled and untrusted, waiting for an admin. A folder
/// built for another plugin API isn't recorded, and a record of one is retired.
pub async fn discover() -> laravel::Result<Vec<ExtensionPlugin>> {
    super::official::seed().await?;
    let now = laravel::now();
    let mut seen = Vec::new();
    for (path, source) in plugin_paths() {
        if built_for_another_api(&manifest::check(&path)) {
            continue;
        }
        register(&path, source).await?;
        seen.push(path.to_string_lossy().to_string());
    }
    retire_incompatible().await?;

    // Plugins whose directory is gone (the pathless official stubs aside)
    let missing = ExtensionPlugin::query()
        .filter(col("path").is_not_null())
        .get()
        .await?
        .into_iter()
        .filter(|plugin| {
            plugin
                .path
                .as_ref()
                .is_some_and(|path| !seen.contains(path) && !Path::new(path).is_dir())
        });
    for plugin in missing {
        db::table("extension_plugins")
            .filter(col("id").eq(plugin.id))
            .update(
                Values::new()
                    .set("available", false)
                    .set("enabled", false)
                    .set("integrity_status", "missing")
                    .set(
                        "trust_state",
                        if plugin.trust_state == "blocked" {
                            "blocked"
                        } else {
                            "pending_review"
                        },
                    )
                    .set(
                        "trust_reason",
                        "Plugin files are missing from disk and require operator review.",
                    )
                    .set("updated_at", now.clone()),
            )
            .await?;
    }
    ExtensionPlugin::query()
        .order_by(ExtensionPlugin::name.asc())
        .get()
        .await
}

/// `PluginManager::validate()`: reads one plugin's files again.
pub async fn validate(plugin: &ExtensionPlugin) -> laravel::Result<ExtensionPlugin> {
    // The stored row, not the caller's copy, which may predate a trust or block
    let plugin = &reload(plugin.id).await?;
    let now = laravel::now();
    let Some(path) = plugin.path.clone() else {
        db::table("extension_plugins")
            .filter(col("id").eq(plugin.id))
            .update(
                Values::new()
                    .set("available", false)
                    .set("enabled", false)
                    .set("last_validated_at", now),
            )
            .await?;
        return reload(plugin.id).await;
    };
    let path = PathBuf::from(path);
    let available = path.is_dir();
    let checked = manifest::check(&path);
    let current = hash_snapshot(&path, checked.string("entrypoint").as_deref());
    let (trust, reason, integrity, enabled) = security_state(Some(plugin), &checked, &current, available);
    let mut values = Values::new();
    if checked.data.is_object() {
        values = manifest_values(&checked, Some(plugin), &plugin.plugin_id);
    }
    values = values
        .set("manifest_hash", current["manifest_hash"].as_str().map(str::to_owned))
        .set(
            "entrypoint_hash",
            current["entrypoint_hash"].as_str().map(str::to_owned),
        )
        .set("plugin_hash", current["plugin_hash"].as_str().map(str::to_owned))
        .set("trust_state", trust)
        .set("trust_reason", reason)
        .set("integrity_status", integrity.clone())
        .set("integrity_verified_at", (integrity == "verified").then(|| now.clone()))
        .set("enabled", enabled)
        .set("available", available)
        .set("last_validated_at", now.clone())
        .set("updated_at", now);
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(values)
        .await?;
    reload(plugin.id).await
}

pub async fn reload(id: i64) -> laravel::Result<ExtensionPlugin> {
    ExtensionPlugin::query()
        .filter(ExtensionPlugin::id.eq(id))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("plugin #{id} is gone")))
}

/// `PluginManager::trust()`: an admin vouches for the plugin's files as they are now, which
/// also installs it. Only a valid plugin with its files present can be trusted.
pub async fn trust(plugin: &ExtensionPlugin, user_id: i64, reason: Option<String>) -> Result<ExtensionPlugin, String> {
    let plugin = validate(plugin).await.map_err(|error| error.to_string())?;
    if plugin.validation_status != "valid" {
        return Err("Only a plugin that passes validation can be trusted.".to_owned());
    }
    let Some(path) = plugin.path.clone().filter(|path| Path::new(path).is_dir()) else {
        return Err("The plugin's files are missing.".to_owned());
    };
    let now = laravel::now();
    let hashes = hash_snapshot(Path::new(&path), plugin.entrypoint.as_deref());
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(
            Values::new()
                .set("trust_state", "trusted")
                .set(
                    "trust_reason",
                    reason.or_else(|| Some("Trusted by an admin.".to_owned())),
                )
                .set("trusted_at", now.clone())
                .set("trusted_by_user_id", user_id)
                .set("trusted_hashes", json_column(&hashes))
                .set("integrity_status", "verified")
                .set("integrity_verified_at", now.clone())
                .set("installation_status", "installed")
                .set("blocked_at", Option::<laravel::time::Timestamp>::None)
                .set("blocked_by_user_id", Option::<i64>::None)
                .set("updated_at", now),
        )
        .await
        .map_err(|error| error.to_string())?;
    reload(plugin.id).await.map_err(|error| error.to_string())
}

/// `PluginManager::block()`: the plugin can't be enabled or run until it's trusted again.
pub async fn block(plugin: &ExtensionPlugin, user_id: i64, reason: Option<String>) -> laravel::Result<ExtensionPlugin> {
    let now = laravel::now();
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(
            Values::new()
                .set("trust_state", "blocked")
                .set(
                    "trust_reason",
                    reason.or_else(|| Some("Blocked by an admin.".to_owned())),
                )
                .set("enabled", false)
                .set("blocked_at", now.clone())
                .set("blocked_by_user_id", user_id)
                .set("updated_at", now),
        )
        .await?;
    reload(plugin.id).await
}

/// Switches a plugin on or off. On needs it installed, valid, trusted and verified.
pub async fn set_enabled(plugin: &ExtensionPlugin, enabled: bool) -> Result<ExtensionPlugin, String> {
    let plugin = validate(plugin).await.map_err(|error| error.to_string())?;
    if enabled
        && !(plugin.is_installed()
            && plugin.available
            && plugin.validation_status == "valid"
            && plugin.is_trusted()
            && plugin.integrity_status == "verified")
    {
        return Err("Only an installed, valid plugin whose files are trusted and unchanged can be enabled.".to_owned());
    }
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(Values::new().set("enabled", enabled).set("updated_at", laravel::now()))
        .await
        .map_err(|error| error.to_string())?;
    reload(plugin.id).await.map_err(|error| error.to_string())
}

/// A settings or action field list's fields, sections opened up.
pub fn flatten_fields(fields: &[Value]) -> Vec<Value> {
    let mut flat = Vec::new();
    for field in fields {
        if field.get("type").and_then(Value::as_str) == Some("section") {
            flat.extend(flatten_fields(
                field
                    .get("fields")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
            ));
        } else {
            flat.push(field.clone());
        }
    }
    flat
}

/// `resolvedSettings()`: each field's saved value, else its default.
pub fn settings_for(plugin: &ExtensionPlugin) -> Value {
    let saved = plugin
        .settings
        .clone()
        .and_then(|settings| settings.as_object().cloned())
        .unwrap_or_default();
    let mut resolved = saved.clone();
    for field in flatten_fields(&plugin.settings_fields()) {
        let Some(id) = field.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !resolved.contains_key(id) {
            resolved.insert(id.to_owned(), field.get("default").cloned().unwrap_or(Value::Null));
        }
    }
    Value::Object(resolved)
}

/// The record ids a `model_select` field may hold for `user_id`.
async fn owned_ids(field: &Value, user_id: i64) -> laravel::Result<Vec<i64>> {
    let Some(table) = field
        .get("model")
        .and_then(Value::as_str)
        .and_then(manifest::model_table)
    else {
        return Ok(Vec::new());
    };
    db::table(table).filter(col("user_id").eq(user_id)).pluck("id").await
}

/// The options a `model_select` field offers `user_id`: `[value, label]` pairs.
pub async fn model_options(field: &Value, user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    let Some(table) = field
        .get("model")
        .and_then(Value::as_str)
        .and_then(manifest::model_table)
    else {
        return Ok(Vec::new());
    };
    let label = field
        .get("label_attribute")
        .and_then(Value::as_str)
        .filter(|attribute| matches!(*attribute, "name" | "title"))
        .unwrap_or("name");
    let rows: Vec<(i64, Option<String>)> = db::table(table)
        .filter(col("user_id").eq(user_id))
        .order_by(col(label).asc())
        .select(["id", label])
        .get::<(i64, Option<String>)>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| (id.to_string(), name.unwrap_or_else(|| format!("#{id}"))))
        .collect())
}

/// `PluginSchemaMapper`'s rules and `assertOwnedModelSelections()`: the submitted values of
/// `fields`, each cast to its type and checked, or the field errors by id.
pub async fn validate_fields(
    fields: &[Value],
    submitted: &Map<String, Value>,
    user_id: i64,
) -> laravel::Result<Result<Map<String, Value>, Vec<(String, String)>>> {
    let mut values = Map::new();
    let mut errors = Vec::new();
    for field in flatten_fields(fields) {
        let Some(id) = field.get("id").and_then(Value::as_str) else {
            continue;
        };
        let kind = field.get("type").and_then(Value::as_str).unwrap_or("text");
        let multiple = field.get("multiple").and_then(Value::as_bool).unwrap_or(false);
        let required = field.get("required").and_then(Value::as_bool).unwrap_or(false);
        let given = submitted.get(id).cloned().unwrap_or(Value::Null);
        let empty = match &given {
            Value::Null => true,
            Value::String(text) => text.trim().is_empty(),
            Value::Array(items) => items.is_empty(),
            _ => false,
        };
        if empty {
            if required {
                errors.push((id.to_owned(), "This field is required.".to_owned()));
            }
            values.insert(
                id.to_owned(),
                match kind {
                    "boolean" => Value::Bool(false),
                    "tags" => json!([]),
                    _ if multiple => json!([]),
                    _ => Value::Null,
                },
            );
            continue;
        }
        let value = match kind {
            "boolean" => Value::Bool(crate::support::json::truthy(&given)),
            "number" => match given
                .as_f64()
                .or_else(|| given.as_str().and_then(|text| text.trim().parse().ok()))
            {
                Some(number) if number.fract() == 0.0 => json!(number as i64),
                Some(number) => json!(number),
                None => {
                    errors.push((id.to_owned(), "This field must be a number.".to_owned()));
                    continue;
                }
            },
            "tags" => json!(
                given
                    .as_array()
                    .map(|items| items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect::<Vec<_>>())
                    .unwrap_or_default()
            ),
            "select" => {
                let allowed: Vec<String> = match field.get("options") {
                    Some(Value::Object(options)) => options.keys().cloned().collect(),
                    Some(Value::Array(options)) => options
                        .iter()
                        .filter_map(|option| option.get("value").or(Some(option)).and_then(scalar))
                        .collect(),
                    _ => Vec::new(),
                };
                let picked: Vec<String> = match &given {
                    Value::Array(items) => items.iter().filter_map(scalar).collect(),
                    other => scalar(other).into_iter().collect(),
                };
                if picked.iter().any(|value| !allowed.contains(value)) {
                    errors.push((id.to_owned(), "The selected value is invalid.".to_owned()));
                    continue;
                }
                if multiple { json!(picked) } else { json!(picked.first()) }
            }
            "model_select" => {
                let owned = owned_ids(&field, user_id).await?;
                let picked: Vec<i64> = match &given {
                    Value::Array(items) => items.iter().filter_map(as_id).collect(),
                    other => as_id(other).into_iter().collect(),
                };
                if picked.iter().any(|id| !owned.contains(id)) {
                    errors.push((id.to_owned(), "The selected record is invalid.".to_owned()));
                    continue;
                }
                if multiple { json!(picked) } else { json!(picked.first()) }
            }
            // The forms' `Cron` rule
            "cron" => {
                let expression = scalar(&given).unwrap_or_default().trim().to_owned();
                match crate::support::cron::next_run(&expression, &laravel::time::tz::TimeZone::UTC) {
                    crate::support::cron::NextRun::At(_) => Value::String(expression),
                    crate::support::cron::NextRun::Invalid => {
                        errors.push((id.to_owned(), "This field must be a valid CRON expression.".to_owned()));
                        continue;
                    }
                    crate::support::cron::NextRun::Never => {
                        errors.push((
                            id.to_owned(),
                            "This field is syntactically valid but never occurs on a calendar.".to_owned(),
                        ));
                        continue;
                    }
                }
            }
            _ => Value::String(scalar(&given).unwrap_or_default()),
        };
        values.insert(id.to_owned(), value);
    }
    Ok(if errors.is_empty() { Ok(values) } else { Err(errors) })
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn as_id(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// `updateSettings()`: saves the checked settings over the resolved ones.
pub async fn save_settings(plugin: &ExtensionPlugin, settings: Map<String, Value>) -> laravel::Result<()> {
    let mut merged = settings_for(plugin).as_object().cloned().unwrap_or_default();
    merged.extend(settings);
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(
            Values::new()
                .set("settings", json_column(&Value::Object(merged)))
                .set("updated_at", laravel::now()),
        )
        .await?;
    Ok(())
}

/// Which run an invocation is.
#[derive(Clone, Debug)]
pub enum Kind {
    Action(String),
    Hook(String),
}

/// `prepareRun()` for a new run: queued until the job picks it up.
pub async fn queue_run(
    plugin: &ExtensionPlugin,
    kind: Kind,
    payload: Value,
    trigger: &str,
    dry_run: bool,
    user_id: Option<i64>,
) -> laravel::Result<i64> {
    let now = laravel::now();
    let (invocation, action, hook) = match &kind {
        Kind::Action(name) => ("action", Some(name.clone()), None),
        Kind::Hook(name) => ("hook", None, Some(name.clone())),
    };
    let id = db::table("extension_plugin_runs")
        .insert_get_id(
            Values::new()
                .set("extension_plugin_id", plugin.id)
                .set("user_id", user_id)
                .set("trigger", trigger)
                .set("invocation_type", invocation)
                .set("action", action)
                .set("hook", hook)
                .set("dry_run", dry_run)
                .set("status", "pending")
                .set("payload", json_column(&payload))
                .set("progress", 0)
                .set("created_at", now.clone())
                .set("updated_at", now),
            "id",
        )
        .await?;
    crate::jobs::ExecutePluginInvocation { run_id: id }.dispatch().await?;
    Ok(id)
}

/// `plugins:run-scheduled` (every minute): queues each due schedule of every runnable plugin
/// with the `scheduled` capability. A schedule is due when its toggle setting is on (or it has
/// none) and its cron, the setting's or the manifest's, matches this minute. It's skipped while
/// a run of its action is still pending or running, so a slow check never piles up. The run
/// acts for the admin who trusted the plugin, whose records its settings pick from.
pub async fn run_due_schedules() -> laravel::Result<usize> {
    if !crate::config::editor().plugins_enabled() {
        return Ok(0);
    }
    let timezone = crate::support::settings::GeneralSettings::load().await?.timezone();
    let now = crate::support::app_time::instant();
    let plugins = ExtensionPlugin::query()
        .filter(ExtensionPlugin::enabled.eq(true))
        .get()
        .await?;
    let mut queued = 0;
    for plugin in plugins.iter().filter(|plugin| {
        plugin.can_run()
            && plugin.capability_names().iter().any(|name| name == "scheduled")
            && plugin.permission_names().iter().any(|name| name == "scheduled_runs")
    }) {
        let Some(path) = plugin.path.as_deref() else {
            continue;
        };
        let checked = manifest::check(Path::new(path));
        if !checked.valid() {
            continue;
        }
        let settings = settings_for(plugin);
        for schedule in checked.list("schedules").as_array().into_iter().flatten() {
            let Some(action) = schedule.get("action").and_then(Value::as_str) else {
                continue;
            };
            let enabled = schedule
                .get("enabled_setting")
                .and_then(Value::as_str)
                .is_none_or(|setting| settings.get(setting).is_some_and(truthy));
            let cron = schedule
                .get("cron_setting")
                .and_then(Value::as_str)
                .and_then(|setting| settings.get(setting))
                .and_then(Value::as_str)
                .filter(|cron| !cron.trim().is_empty())
                .or_else(|| schedule.get("cron").and_then(Value::as_str));
            if !enabled || !cron.is_some_and(|cron| crate::support::cron::is_due(cron, &timezone, now)) {
                continue;
            }
            let busy = ExtensionPluginRun::query()
                .filter(ExtensionPluginRun::extension_plugin_id.eq(plugin.id))
                .filter(ExtensionPluginRun::action.eq(action))
                .filter(ExtensionPluginRun::status.is_in(vec!["pending", "running"]))
                .exists()
                .await?;
            if busy {
                continue;
            }
            queue_run(
                plugin,
                Kind::Action(action.to_owned()),
                json!({"source": "schedule"}),
                "schedule",
                false,
                plugin.trusted_by_user_id,
            )
            .await?;
            queued += 1;
        }
    }
    Ok(queued)
}

/// A setting's value read as on: `true`, a nonzero number, or a string other than `""`,
/// `"0"` and `"false"`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !matches!(text.trim(), "" | "0" | "false"),
        _ => false,
    }
}

/// `PluginHookDispatcher::dispatch()`: queues a run of every enabled plugin that subscribes to
/// `hook`, for `user_id` (the owner the hook fired for). Hook runs are dry runs unless asked.
pub async fn dispatch_hook(hook: &str, user_id: i64, payload: Value, options: &Value) -> laravel::Result<()> {
    if !crate::config::editor().plugins_enabled() {
        return Ok(());
    }
    let dry_run = options.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
    let trigger = options
        .get("trigger")
        .and_then(Value::as_str)
        .unwrap_or("hook")
        .to_owned();
    let plugins = ExtensionPlugin::query()
        .filter(ExtensionPlugin::enabled.eq(true))
        .filter(ExtensionPlugin::available.eq(true))
        .filter(ExtensionPlugin::installation_status.eq("installed"))
        .filter(ExtensionPlugin::validation_status.eq("valid"))
        .filter(ExtensionPlugin::trust_state.eq("trusted"))
        .filter(ExtensionPlugin::integrity_status.eq("verified"))
        .get()
        .await?;
    for plugin in plugins
        .iter()
        .filter(|plugin| plugin.hook_names().iter().any(|name| name == hook))
    {
        queue_run(
            plugin,
            Kind::Hook(hook.to_owned()),
            payload.clone(),
            &trigger,
            dry_run,
            Some(user_id),
        )
        .await?;
    }
    Ok(())
}

async fn log_line(run_id: i64, level: &str, message: &str, context: Value) -> laravel::Result<()> {
    let now = laravel::now();
    db::table("extension_plugin_run_logs")
        .insert(
            Values::new()
                .set("extension_plugin_run_id", run_id)
                .set("level", level)
                .set("message", message)
                .set("context", json_column(&context))
                .set("created_at", now.clone())
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}

/// `failRun()`.
async fn fail(run_id: i64, message: &str) -> laravel::Result<()> {
    log_line(run_id, "error", message, json!({})).await?;
    let now = laravel::now();
    db::table("extension_plugin_runs")
        .filter(col("id").eq(run_id))
        .update(
            Values::new()
                .set("status", "failed")
                .set("summary", message)
                .set("progress_message", message)
                .set("last_heartbeat_at", now.clone())
                .set(
                    "result",
                    json_column(&json!({"status": "failed", "success": false, "summary": message, "data": {}})),
                )
                .set("finished_at", now.clone())
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}

/// `finishRun()`.
async fn finish(run_id: i64, outcome: &Outcome) -> laravel::Result<()> {
    let status = if outcome.status == "cancelled" {
        "cancelled"
    } else if outcome.success {
        "completed"
    } else {
        "failed"
    };
    log_line(
        run_id,
        if outcome.success { "info" } else { "error" },
        &outcome.summary,
        json!({"result": outcome.data}),
    )
    .await?;
    let now = laravel::now();
    let mut values = Values::new()
        .set("status", status)
        .set(
            "result",
            json_column(&json!({"status": status, "success": outcome.success, "summary": outcome.summary, "data": outcome.data})),
        )
        .set("summary", outcome.summary.clone())
        .set("progress_message", outcome.summary.clone())
        .set("last_heartbeat_at", now.clone())
        .set("cancel_requested", false)
        .set("cancelled_at", (status == "cancelled").then(|| now.clone()))
        .set("finished_at", now.clone())
        .set("updated_at", now);
    if status == "completed" {
        values = values.set("progress", 100);
    }
    db::table("extension_plugin_runs")
        .filter(col("id").eq(run_id))
        .update(values)
        .await?;
    Ok(())
}

/// `executeAction()` and `executeHook()`: runs a queued run's plugin, once it's still allowed to.
pub async fn execute(run_id: i64) -> laravel::Result<()> {
    let Some(run) = ExtensionPluginRun::query()
        .filter(ExtensionPluginRun::id.eq(run_id))
        .first()
        .await?
    else {
        return Ok(());
    };
    if run.status != "pending" {
        return Ok(());
    }
    let Some(plugin) = ExtensionPlugin::query()
        .filter(ExtensionPlugin::id.eq(run.extension_plugin_id))
        .first()
        .await?
    else {
        return fail(run_id, "The plugin no longer exists.").await;
    };
    let plugin = validate(&plugin).await?;
    if !crate::config::editor().plugins_enabled() || !plugin.can_run() {
        return fail(
            run_id,
            "The plugin isn't enabled, trusted and unchanged, so it didn't run.",
        )
        .await;
    }
    let now = laravel::now();
    db::table("extension_plugin_runs")
        .filter(col("id").eq(run_id))
        .update(
            Values::new()
                .set("status", "running")
                .set("started_at", now.clone())
                .set("last_heartbeat_at", now.clone())
                .set("updated_at", now),
        )
        .await?;

    let payload = run.payload.clone().unwrap_or(json!({}));
    let user = match run.user_id {
        Some(id) => User::query().filter(User::id.eq(id)).first().await?,
        None => None,
    };
    let (function, name) = match (&run.invocation_type[..], &run.action, &run.hook) {
        ("action", Some(action), _) => ("runAction", action.clone()),
        ("hook", _, Some(hook)) => ("runHook", hook.clone()),
        _ => return fail(run_id, "The run names no action or hook.").await,
    };
    if function == "runAction" {
        let Some(definition) = plugin.action(&name) else {
            return fail(run_id, &format!("Unsupported action [{name}].")).await;
        };
        let fields = definition
            .get("fields")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let submitted = payload.as_object().cloned().unwrap_or_default();
        if let Err(errors) = validate_fields(&fields, &submitted, run.user_id.unwrap_or_default()).await? {
            let message = errors
                .iter()
                .map(|(field, error)| format!("{field}: {error}"))
                .collect::<Vec<_>>()
                .join(" ");
            return fail(run_id, &format!("The action's input isn't valid. {message}")).await;
        }
    }
    let Some(source) = plugin
        .path
        .as_ref()
        .zip(plugin.entrypoint.as_ref())
        .and_then(|(path, entry)| std::fs::read_to_string(Path::new(path).join(entry)).ok())
    else {
        return fail(run_id, "The plugin's entrypoint couldn't be read.").await;
    };

    let info = json!({
        "plugin": {"id": plugin.plugin_id, "name": plugin.name, "version": plugin.version},
        "settings": settings_for(&plugin),
        "dryRun": run.dry_run,
        "trigger": run.trigger,
        "hook": run.hook,
        "user": user.as_ref().map(|user| json!({"id": user.id, "name": user.name})),
    });
    let host = Arc::new(Host {
        run_id,
        plugin_id: plugin.plugin_id.clone(),
        user_id: run.user_id,
        permissions: plugin.permission_names(),
        dry_run: run.dry_run,
    });
    let invocation = Invocation {
        function,
        name,
        payload,
        info,
    };
    let outcome = laravel::task::spawn_blocking(move || runtime::run(&source, invocation, host, RUN_TIMEOUT))
        .await
        .unwrap_or_else(|error| Outcome::failure(format!("The plugin's run stopped unexpectedly: {error}")));
    finish(run_id, &outcome).await
}

/// `requestCancellation()`: asks a pending or running run to stop at its next heartbeat. A
/// pending one is cancelled at once.
pub async fn request_cancellation(run: &ExtensionPluginRun) -> laravel::Result<()> {
    let now = laravel::now();
    let mut values = Values::new()
        .set("cancel_requested", true)
        .set("cancel_requested_at", now.clone())
        .set("updated_at", now.clone());
    if run.status == "pending" {
        values = values
            .set("status", "cancelled")
            .set("cancelled_at", now.clone())
            .set("finished_at", now)
            .set("summary", "Cancelled before it started.");
    }
    db::table("extension_plugin_runs")
        .filter(col("id").eq(run.id))
        .update(values)
        .await?;
    Ok(())
}

/// `recoverStaleRuns()`: marks the runs whose worker is gone (a restart mid-run) as `stale`, so
/// they don't stay running: a running run whose last heartbeat is older than
/// `heartbeat_minutes` (or, with none, that started more than `minimum_runtime_minutes` ago),
/// and a pending one no worker took within `minimum_runtime_minutes`. Each is checked again
/// under its row lock, so a run that checks in meanwhile is left alone.
pub async fn recover_stale_runs(heartbeat_minutes: i64, minimum_runtime_minutes: i64) -> laravel::Result<usize> {
    let now = laravel::now();
    let heartbeat_cutoff = now.checked_sub(heartbeat_minutes.minutes()).unwrap_or(now.clone());
    let runtime_cutoff = now
        .checked_sub(minimum_runtime_minutes.minutes())
        .unwrap_or(now.clone());
    let abandoned = move || {
        (ExtensionPluginRun::status.eq("running")
            & ExtensionPluginRun::started_at.is_not_null()
            & ((ExtensionPluginRun::last_heartbeat_at.is_not_null()
                & ExtensionPluginRun::last_heartbeat_at.lt(heartbeat_cutoff.clone()))
                | (ExtensionPluginRun::last_heartbeat_at.is_null()
                    & ExtensionPluginRun::started_at.lt(runtime_cutoff.clone()))))
            | (ExtensionPluginRun::status.eq("pending") & ExtensionPluginRun::updated_at.lt(runtime_cutoff.clone()))
    };
    let candidates = ExtensionPluginRun::query()
        .filter(abandoned())
        .pluck(ExtensionPluginRun::id)
        .await?;
    let mut recovered = 0;
    for id in candidates {
        let abandoned = abandoned.clone();
        recovered += db::transaction(async move |_| {
            let Some(run) = ExtensionPluginRun::query()
                .filter(ExtensionPluginRun::id.eq(id) & abandoned())
                .lock_for_update()
                .first()
                .await?
            else {
                return Ok::<_, laravel::Error>(0);
            };
            let was_pending = run.status == "pending";
            let summary = if was_pending {
                "Run was queued but no worker picked it up. Marked stale.".to_owned()
            } else {
                run.progress_message
                    .clone()
                    .or_else(|| run.summary.clone())
                    .unwrap_or_else(|| "Run lost its heartbeat and was marked stale.".to_owned())
            };
            log_line(
                run.id,
                "warning",
                if was_pending {
                    "The run was never picked up by a worker, so it was marked stale."
                } else {
                    "The run's heartbeat expired (its worker stopped), so it was marked stale."
                },
                json!({
                    "previous_status": run.status,
                    "last_heartbeat_at": run.last_heartbeat_at.map(|at| at.to_string()),
                }),
            )
            .await?;
            let now = laravel::now();
            let mut values = Values::new()
                .set("status", "stale")
                .set("summary", summary.clone())
                .set("stale_at", now.clone())
                .set(
                    "result",
                    json_column(&json!({
                        "status": "stale",
                        "success": false,
                        "summary": summary,
                        "data": {"run_state": run.run_state.clone().unwrap_or(json!({}))},
                    })),
                )
                .set("updated_at", now.clone());
            if run.finished_at.is_none() {
                values = values.set("finished_at", now);
            }
            db::table("extension_plugin_runs")
                .filter(col("id").eq(run.id))
                .update(values)
                .await?;
            Ok(1)
        })
        .await?;
    }
    Ok(recovered)
}

/// `recover_stale_runs` with the configured `PLUGIN_STALE_*` minutes, as the plugin pages and the
/// schedule run it.
pub async fn recover_stale_runs_by_config() -> laravel::Result<usize> {
    let config = crate::config::editor();
    recover_stale_runs(
        config.plugin_stale_heartbeat_minutes(),
        config.plugin_stale_minimum_runtime_minutes(),
    )
    .await
}
