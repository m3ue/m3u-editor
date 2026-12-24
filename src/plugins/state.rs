//! A versioned JSON document scoped to the plugin and the user a run acts for.

use laravel::db::{self, Values, col};
use serde_json::{Value, json};

use super::host::{Answer, Host};
use crate::models::ExtensionPlugin;

const MAX_BYTES: usize = 4 * 1024 * 1024;

impl Host {
    pub(super) async fn read_state(&self) -> Answer {
        let user = self.user()?;
        let plugin = ExtensionPlugin::query()
            .filter(ExtensionPlugin::plugin_id.eq(&self.plugin_id))
            .value(ExtensionPlugin::id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Plugin not found.")?;
        let (revision, value) = db::table("extension_plugin_states")
            .filter(col("extension_plugin_id").eq(plugin) & col("user_id").eq(user))
            .select(["revision", "data"])
            .first::<(i64, Value)>()
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or((0, Value::Null));
        Ok(json!({"revision":revision, "value":value}))
    }

    pub(super) async fn replace_state(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let expected = args["revision"]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or("Expected a nonnegative revision.")?;
        let data = args.get("value").ok_or("Expected a JSON value.")?;
        if data.to_string().len() > MAX_BYTES {
            return Err("Plugin state cannot exceed 4 MiB.".to_owned());
        }
        db::transaction(async |_| {
            // Serialize first writes too, when there is no state row to lock yet.
            let plugin = ExtensionPlugin::query()
                .filter(ExtensionPlugin::plugin_id.eq(&self.plugin_id))
                .lock_for_update()
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg("Plugin not found."))?;
            let row = || {
                db::table("extension_plugin_states")
                    .filter(col("extension_plugin_id").eq(plugin.id) & col("user_id").eq(user))
            };
            let revision = row().value::<i64>("revision").await?.unwrap_or(0);
            if revision != expected {
                return Err(laravel::Error::msg(
                    "Plugin state changed. Read the latest revision before saving.",
                ));
            }
            if self.dry_run {
                return Ok(json!({"revision":revision,"dry_run":true}));
            }
            let values = Values::new().set("revision", revision + 1).set("data", data.clone());
            if revision == 0 {
                db::table("extension_plugin_states")
                    .insert(values.set("extension_plugin_id", plugin.id).set("user_id", user))
                    .await?;
            } else {
                row().update(values).await?;
            }
            Ok(json!({"revision":revision + 1,"dry_run":false}))
        })
        .await
        .map_err(|e| e.to_string())
    }
}
