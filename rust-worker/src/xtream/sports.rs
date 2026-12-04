//! Sports (`SportsService`): fixtures, channels, teams and follows from ESPN and TheSportsDB.

use serde_json::Value;

use crate::support::settings::GeneralSettings;

/// `SportsService::isEnabled()`: ESPN is on, or TheSportsDB is on with a usable key.
pub fn is_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("sports_espn_enabled", false)
        || (settings.bool("sports_tsdb_enabled", false)
            && is_usable_tsdb_key(settings.string("sports_tsdb_api_key").unwrap_or_default().trim()))
}

/// `TheSportsDbService::FREE_KEY`: the shared test key, which doesn't serve the app.
const TSDB_FREE_KEY: &str = "123";

/// `TheSportsDbService::isUsableKey()`.
fn is_usable_tsdb_key(key: &str) -> bool {
    let key = key.trim();
    !key.is_empty() && key != TSDB_FREE_KEY
}

/// The panel's `sports` capability.
pub async fn capability(_settings: &GeneralSettings) -> laravel::Result<Value> {
    todo!("sports capability")
}
