//! The editor's General Settings (Spatie settings: one `settings` row per property in the
//! `general` group, its value as JSON). A property without a row reads as the class default,
//! which every caller passes, as PHP's `GeneralSettings` would hold it.

use std::collections::HashMap;

use laravel::db::{self, Values, col};
use laravel::time::tz::TimeZone;
use serde_json::Value;

#[derive(db::FromRow)]
struct Row {
    name: String,
    payload: Value,
}

/// A snapshot of the `general` settings.
#[derive(Debug, Default, Clone)]
pub struct GeneralSettings(HashMap<String, Value>);

impl GeneralSettings {
    pub async fn load() -> laravel::Result<Self> {
        let rows: Vec<Row> = db::table("settings")
            .filter(col("group").eq("general"))
            .select(["name", "payload"])
            .get()
            .await?;
        Ok(Self(rows.into_iter().map(|row| (row.name, row.payload)).collect()))
    }

    /// `GeneralSettings::save()`: writes each property's payload (Spatie's upsert on `group`
    /// and `name`, without timestamps), skipping the locked ones as Spatie does.
    pub async fn save(values: Vec<(String, Value)>) -> laravel::Result<()> {
        if values.is_empty() {
            return Ok(());
        }
        let locked: Vec<String> = db::table("settings")
            .filter(col("group").eq("general") & col("locked").eq(true))
            .pluck("name")
            .await?;
        let rows: Vec<Values> = values
            .into_iter()
            .filter(|(name, _)| !locked.contains(name))
            .map(|(name, payload)| {
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", payload)
            })
            .collect();
        if !rows.is_empty() {
            db::table("settings")
                .upsert(rows, ["group", "name"], ["payload"])
                .await?;
        }
        Ok(())
    }

    /// A property's value: `None` for a missing row (the class default applies) or `null`.
    pub fn value(&self, name: &str) -> Option<&Value> {
        self.0.get(name).filter(|value| !value.is_null())
    }

    /// A string property, or `None` when it's null or missing.
    pub fn string(&self, name: &str) -> Option<String> {
        self.value(name).map(|value| match value {
            Value::String(text) => text.clone(),
            other => super::json::to_string(other),
        })
    }

    /// A boolean property (`?bool`), or `default` when it's null or missing.
    pub fn bool(&self, name: &str, default: bool) -> bool {
        self.value(name).map_or(default, super::json::truthy)
    }

    /// `failedRetryCooldownMinutes()`: `FAILED_RETRY_COOLDOWN_MINUTES`, else the setting, else
    /// 15 (a zero falls through, as PHP's `?:` does).
    pub fn failed_retry_cooldown_minutes(&self) -> i64 {
        crate::config::editor()
            .failed_retry_cooldown_minutes()
            .unwrap_or_else(|| {
                self.value("failed_retry_cooldown_minutes")
                    .map(super::json::int)
                    .filter(|minutes| *minutes != 0)
                    .unwrap_or(15)
            })
    }

    /// `UrlIsAllowed`'s list: `ALLOWED_PLAYLIST_DOMAINS`, else the `allowed_urls` setting, else
    /// none (any URL is allowed).
    pub fn allowed_urls(&self) -> Option<Vec<String>> {
        crate::config::editor().allowed_playlist_domains().or_else(|| {
            let urls: Vec<String> = self
                .value("allowed_urls")
                .and_then(Value::as_array)?
                .iter()
                .map(super::json::to_string)
                .collect();
            (!urls.is_empty()).then_some(urls)
        })
    }

    /// The editor's timezone for a request (`AppServiceProvider::applyTimezoneFromSettings()`):
    /// `TZ` when set, else the `app_timezone` setting when it names a zone, else
    /// `config('app.timezone')` (`APP_TIMEZONE`, else UTC).
    pub fn timezone(&self) -> TimeZone {
        TimeZone::get(&self.timezone_name()).unwrap_or(TimeZone::UTC)
    }

    /// `config('app.timezone')` after the settings apply it: the timezone's name.
    pub fn timezone_name(&self) -> String {
        let editor = crate::config::editor();
        editor
            .tz
            .filter(|zone| !zone.is_empty())
            .or_else(|| self.string("app_timezone").filter(|zone| TimeZone::get(zone).is_ok()))
            .or_else(|| editor.app_timezone.filter(|zone| !zone.is_empty()))
            .unwrap_or_else(|| "UTC".into())
    }
}
