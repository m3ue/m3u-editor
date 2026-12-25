//! A plugin's keyed entries for the run's user (`ctx.store`), each kept until it expires, and the
//! names a run holds so another of the plugin's runs doesn't do the same work (`ctx.locks`).

use laravel::db::{self, Values, col};
use serde_json::{Map, Value, json};

use super::host::{Answer, Host};
use crate::models::ExtensionPlugin;

/// The most entries one call reads or writes.
const MAX_BATCH: usize = 500;
/// The most entries a plugin keeps for one user.
const MAX_ENTRIES: u64 = 100_000;
const MAX_VALUE_BYTES: usize = 256 * 1024;
const MAX_KEY_LENGTH: usize = 255;

fn failed(error: laravel::Error) -> String {
    error.to_string()
}

fn now() -> i64 {
    laravel::time::Timestamp::now().as_second()
}

fn checked_key(key: &str) -> Result<&str, String> {
    if key.is_empty() || key.chars().count() > MAX_KEY_LENGTH || key.contains('\0') {
        return Err(format!("A key must be 1 to {MAX_KEY_LENGTH} characters."));
    }
    Ok(key)
}

fn keys(args: &Value) -> Result<Vec<String>, String> {
    let keys = args
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("Expected a list of keys.")?;
    if keys.len() > MAX_BATCH {
        return Err(format!("Up to {MAX_BATCH} keys can be used at once."));
    }
    keys.iter()
        .map(|key| {
            key.as_str()
                .ok_or_else(|| "Each key must be text.".to_owned())
                .and_then(checked_key)
                .map(str::to_owned)
        })
        .collect()
}

impl Host {
    async fn record_id(&self) -> Result<i64, String> {
        ExtensionPlugin::query()
            .filter(ExtensionPlugin::plugin_id.eq(&self.plugin_id))
            .value(ExtensionPlugin::id)
            .await
            .map_err(failed)?
            .ok_or_else(|| "Plugin not found.".to_owned())
    }

    /// The entries of `keys` that haven't expired, by key.
    pub(super) async fn store_get(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let keys = keys(args)?;
        let rows: Vec<(String, Value)> = db::table("extension_plugin_entries")
            .filter(col("extension_plugin_id").eq(self.record_id().await?) & col("user_id").eq(user))
            .filter(col("key").is_in(keys))
            .filter(col("expires_at").is_null() | col("expires_at").gt(now()))
            .select(["key", "value"])
            .get()
            .await
            .map_err(failed)?;
        Ok(Value::Object(rows.into_iter().collect::<Map<_, _>>()))
    }

    /// Saves entries, all of them or none, for `ttl` seconds (kept until deleted without one).
    pub(super) async fn store_set(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let entries = args
            .get("entries")
            .and_then(Value::as_object)
            .ok_or("Expected an object of entries by key.")?;
        if entries.len() > MAX_BATCH {
            return Err(format!("Up to {MAX_BATCH} entries can be saved at once."));
        }
        let expires_at = match args.get("ttl").unwrap_or(&Value::Null) {
            Value::Null => None,
            ttl => Some(
                ttl.as_i64()
                    .filter(|seconds| *seconds > 0)
                    .and_then(|seconds| now().checked_add(seconds))
                    .ok_or("The ttl must be a whole number of seconds above 0.")?,
            ),
        };
        for (key, value) in entries {
            checked_key(key)?;
            if value.to_string().len() > MAX_VALUE_BYTES {
                return Err(format!(
                    "The entry [{key}] is larger than {} KB.",
                    MAX_VALUE_BYTES / 1024
                ));
            }
        }
        if self.dry_run || entries.is_empty() {
            return Ok(json!({"saved": 0, "dry_run": self.dry_run}));
        }
        let plugin = self.record_id().await?;
        let kept = db::table("extension_plugin_entries")
            .filter(col("extension_plugin_id").eq(plugin) & col("user_id").eq(user))
            .filter(col("key").is_not_in(entries.keys().cloned().collect::<Vec<_>>()))
            .count()
            .await
            .map_err(failed)?;
        if kept as u64 + entries.len() as u64 > MAX_ENTRIES {
            return Err(format!(
                "A plugin can keep up to {MAX_ENTRIES} entries for a user. Delete some, or save them with a ttl."
            ));
        }
        let rows: Vec<Values> = entries
            .iter()
            .map(|(key, value)| {
                Values::new()
                    .set("extension_plugin_id", plugin)
                    .set("user_id", user)
                    .set("key", key.clone())
                    .set("value", value.clone())
                    .set("expires_at", expires_at)
            })
            .collect();
        db::table("extension_plugin_entries")
            .upsert(rows, ["extension_plugin_id", "user_id", "key"], ["value", "expires_at"])
            .await
            .map_err(failed)?;
        Ok(json!({"saved": entries.len(), "dry_run": false}))
    }

    pub(super) async fn store_delete(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let keys = keys(args)?;
        if self.dry_run {
            return Ok(json!({"deleted": 0, "dry_run": true}));
        }
        let deleted = db::table("extension_plugin_entries")
            .filter(col("extension_plugin_id").eq(self.record_id().await?) & col("user_id").eq(user))
            .filter(col("key").is_in(keys))
            .delete()
            .await
            .map_err(failed)?;
        Ok(json!({"deleted": deleted, "dry_run": false}))
    }

    /// Takes a name for this run, or answers false while another running run of the plugin has
    /// it. A run that ends in any way (a stale one included) no longer holds its names.
    pub(super) async fn acquire_lock(&self, args: &Value) -> Answer {
        let name = checked_key(args["name"].as_str().unwrap_or_default())?;
        db::transaction(async |_| {
            // Serializes two runs taking a name nobody has yet
            let plugin = ExtensionPlugin::query()
                .filter(ExtensionPlugin::plugin_id.eq(&self.plugin_id))
                .lock_for_update()
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg("Plugin not found."))?;
            let holder: Option<i64> = db::table("extension_plugin_locks")
                .join(
                    "extension_plugin_runs",
                    col("extension_plugin_runs.id").eq(col("extension_plugin_locks.extension_plugin_run_id")),
                )
                .filter(col("extension_plugin_locks.extension_plugin_id").eq(plugin.id))
                .filter(col("extension_plugin_locks.name").eq(name))
                .filter(col("extension_plugin_runs.status").eq("running"))
                .value("extension_plugin_runs.id")
                .await?;
            if let Some(holder) = holder {
                return Ok(Value::Bool(holder == self.run_id));
            }
            db::table("extension_plugin_locks")
                .upsert(
                    Values::new()
                        .set("extension_plugin_id", plugin.id)
                        .set("name", name)
                        .set("extension_plugin_run_id", self.run_id),
                    ["extension_plugin_id", "name"],
                    ["extension_plugin_run_id"],
                )
                .await?;
            Ok(Value::Bool(true))
        })
        .await
        .map_err(failed)
    }

    /// Gives a name this run holds back before it ends.
    pub(super) async fn release_lock(&self, args: &Value) -> Answer {
        let name = checked_key(args["name"].as_str().unwrap_or_default())?;
        let released = db::table("extension_plugin_locks")
            .filter(col("extension_plugin_id").eq(self.record_id().await?) & col("name").eq(name))
            .filter(col("extension_plugin_run_id").eq(self.run_id))
            .delete()
            .await
            .map_err(failed)?;
        Ok(Value::Bool(released > 0))
    }
}
