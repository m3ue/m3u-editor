//! A playlist's provider accounts outside the proxy: `RefreshPlaylistProfiles`' finish (each
//! profile's `ProfileService::storeProviderInfo()` and expiry check), the primary profile
//! `ProfileService::syncPrimaryProfile()` keeps in step with the playlist, and the
//! `PlaylistUpdated` listener an Eloquent save of a playlist fires.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde::Serialize;
use serde_json::Value;

use crate::playlist::xtream_account::{self, Outcome, ProfileCall};
use crate::playlist::xtream_connection::{self, Account};
use crate::post_process;
use crate::proxy::profiles::PlaylistProfile;
use crate::support::{app_time, json, php_cache, settings::GeneralSettings};

/// One profile's call, as `RefreshPlaylistProfiles` made it.
#[derive(Debug, Serialize)]
pub struct Refreshed {
    pub profile_id: i64,
    pub outcome: Outcome,
}

#[derive(db::FromRow)]
struct PlaylistRow {
    user_id: Option<i64>,
    xtream: Option<bool>,
    xtream_config: Option<Value>,
    profiles_enabled: Option<bool>,
}

async fn playlist(playlist_id: i64) -> laravel::Result<Option<PlaylistRow>> {
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select(["user_id", "xtream", "xtream_config", "profiles_enabled"])
        .first()
        .await
}

async fn timezone() -> laravel::Result<TimeZone> {
    Ok(GeneralSettings::load().await?.timezone())
}

/// `PlaylistProfilesRefreshed`: each profile's promoted URL and cooldown recorded, then its
/// provider info stored and its expiry checked.
pub async fn finish_refresh(results: &[Refreshed], calls: &[ProfileCall]) -> laravel::Result<()> {
    let timezone = timezone().await?;
    for Refreshed { profile_id, outcome } in results {
        let Some(profile) = PlaylistProfile::query()
            .filter(PlaylistProfile::id.eq(*profile_id))
            .first()
            .await?
        else {
            continue;
        };
        if let Err(error) = finish_one(&profile, outcome, calls, &timezone).await {
            tracing::error!(profile_id = profile.id, %error, "Error refreshing profile {}", profile.id);
        }
    }
    Ok(())
}

async fn finish_one(
    profile: &PlaylistProfile,
    outcome: &Outcome,
    calls: &[ProfileCall],
    timezone: &TimeZone,
) -> laravel::Result<()> {
    if let Some(url) = outcome.promoted_url.as_deref().filter(|url| !url.trim().is_empty()) {
        xtream_connection::promote_url(profile.playlist_id, url, timezone).await?;
    }
    if outcome.cooldown_started
        && let Some(xtream) = calls
            .iter()
            .find(|call| call.profile_id == profile.id)
            .and_then(|call| call.xtream.as_ref())
    {
        xtream_connection::start_rate_limit_cooldown(xtream).await;
    }
    if let Some(error) = &outcome.error {
        // A profile the editor couldn't connect to was logged at hand-off
        if error != "failed to create XtreamService" {
            tracing::error!(profile_id = profile.id, exception = %error, "Error refreshing profile {}", profile.id);
        }
        return refreshed(profile.id, false, timezone).await;
    }
    let info = outcome.info.clone().unwrap_or(Value::Null);
    let stored = store_provider_info(profile, &info, timezone).await?;
    refreshed(profile.id, stored, timezone).await
}

/// `ProfileService::storeProviderInfo()`: false when nothing came back.
async fn store_provider_info(profile: &PlaylistProfile, info: &Value, timezone: &TimeZone) -> laravel::Result<bool> {
    // `array $userInfo` given `is_array($info) ? $info : []`, then `if ($userInfo)`
    let filled = match info {
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => false,
    };
    if !filled {
        tracing::warn!("Failed to get user info for profile {}", profile.id);
        return Ok(false);
    }
    let max_connections = info
        .pointer("/user_info/max_connections")
        .filter(|value| !value.is_null())
        .map_or(1, json::int);
    let update_max_streams = profile.max_streams.is_none_or(|max| max <= 0);
    let now = app_time::now(timezone);
    let mut values = Values::new()
        .set("provider_info", info.clone())
        .set("provider_info_updated_at", now)
        .set("updated_at", now);
    if update_max_streams && max_connections > 0 {
        values = values.set("max_streams", max_connections);
    }
    db::table("playlist_profiles")
        .filter(col("id").eq(profile.id))
        .update(values)
        .await?;
    // The model's `saved` hook
    php_cache::forget_many(&[format!("playlist_profile:{}:provider_info", profile.id)]).await;
    tracing::info!(
        max_connections,
        updated_max_streams = update_max_streams && max_connections > 1,
        "Refreshed provider info for profile {}",
        profile.id
    );
    Ok(true)
}

/// `RefreshPlaylistProfiles::refreshed()`: the expiry checks after a successful refresh.
async fn refreshed(profile_id: i64, success: bool, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(profile) = PlaylistProfile::query()
        .filter(PlaylistProfile::id.eq(profile_id))
        .first()
        .await?
    else {
        return Ok(());
    };
    if !success {
        tracing::warn!(
            playlist_id = profile.playlist_id,
            "Failed to refresh profile {}",
            profile.id
        );
        return Ok(());
    }
    tracing::info!(
        playlist_id = profile.playlist_id,
        "Successfully refreshed profile {}",
        profile.id
    );

    // `checkExpirationWarning()`, read from the stored info (never the page cache's copy)
    let now = app_time::instant();
    let expires = expires_at(profile.provider_info.as_ref(), timezone);
    let state = Expiry {
        is_primary: profile.is_primary,
        enabled: profile.enabled,
        provider_info: profile.provider_info.as_ref(),
    };
    if let Some(enabled) = expiry_change(&state, now, timezone) {
        db::table("playlist_profiles")
            .filter(col("id").eq(profile_id))
            .update(
                Values::new()
                    .set("enabled", enabled)
                    .set("updated_at", app_time::now(timezone)),
            )
            .await?;
        if enabled {
            tracing::info!(
                "Re-enabled primary profile {}: subscription no longer reported as expired",
                profile.id
            );
        } else {
            tracing::info!("Auto-disabled expired profile {}", profile.id);
        }
    }
    match expires {
        Some(expires) if expires <= now => tracing::warn!("Profile {} has EXPIRED", profile.id),
        Some(expires) => {
            let days = (expires.as_second() - now.as_second()) as f64 / 86_400.0;
            if days <= 7.0 {
                tracing::warn!("Profile {} expires in {days} days", profile.id);
            }
        }
        None => {}
    }
    Ok(())
}

/// What `checkExpirationWarning()` does to a profile's `enabled`: an expired profile is
/// disabled, and a primary (which has no toggle in the UI) the expiry disabled is enabled
/// again once the provider reports a working account that isn't expired.
fn expiry_change(profile: &Expiry<'_>, now: Timestamp, timezone: &TimeZone) -> Option<bool> {
    let expired = expires_at(profile.provider_info, timezone).is_some_and(|expires| expires <= now);
    if profile.is_primary && !profile.enabled && !expired && reports_active_account(profile.provider_info) {
        return Some(true);
    }
    (expired && profile.enabled).then_some(false)
}

/// The profile columns the expiry check reads.
struct Expiry<'a> {
    is_primary: bool,
    enabled: bool,
    provider_info: Option<&'a Value>,
}

/// `SubscriptionExpiryService::expiresAt()`: a Unix time, or a date the app's timezone reads;
/// none for a blank, zero or unreadable `exp_date`.
pub(crate) fn expires_at(provider_info: Option<&Value>, timezone: &TimeZone) -> Option<Timestamp> {
    let value = provider_info?.pointer("/user_info/exp_date")?;
    if json::blank(Some(value)) {
        return None;
    }
    if json::is_numeric(value) {
        let seconds = json::int(value);
        return (seconds > 0).then(|| Timestamp::from_second(seconds).ok()).flatten();
    }
    let text = json::to_string(value);
    let text = text.trim();
    if let Some(zoned) = crate::support::carbon::parse_iso(text) {
        return Some(zoned.timestamp());
    }
    let local: DateTime = if text.len() == 10 {
        format!("{text}T00:00:00").parse().ok()?
    } else {
        text.replacen(' ', "T", 1).parse().ok()?
    };
    local
        .to_zoned_datetime(timezone.clone())
        .ok()
        .map(|zoned| zoned.timestamp())
}

/// `providerReportsActiveAccount()`: authenticated and not expired, banned or disabled.
fn reports_active_account(provider_info: Option<&Value>) -> bool {
    let user_info = provider_info.and_then(|info| info.get("user_info"));
    let field = |key: &str| {
        user_info
            .and_then(|info| info.get(key))
            .filter(|value| !value.is_null())
    };
    let status = field("status")
        .map_or_else(|| "active".to_owned(), json::to_string)
        .to_lowercase();
    field("auth").map_or(0, json::int) == 1 && !["expired", "banned", "disabled"].contains(&status.as_str())
}

/// `PlaylistListener::handlePlaylistUpdated()`, for a playlist the worker saved as Eloquent
/// would: the primary profile synced when profiles are on, then the `updated` post processes.
pub async fn playlist_updated(playlist_id: i64) -> laravel::Result<()> {
    let Some(row) = playlist(playlist_id).await? else {
        return Ok(());
    };
    if row.profiles_enabled.unwrap_or(false) {
        sync_primary_profile(playlist_id, &row).await?;
    }
    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Playlist,
            id: playlist_id,
            attributes: None,
        },
        "updated",
        None,
    )
    .await
}

/// `PlaylistListener::ensurePrimaryProfileExists()`, for a source just created with profiles on:
/// its Xtream account's primary profile, unless it has one.
pub async fn ensure_primary_profile(playlist_id: i64) -> laravel::Result<()> {
    let Some(row) = playlist(playlist_id).await? else {
        return Ok(());
    };
    if !row.profiles_enabled.unwrap_or(false) || PlaylistProfile::primary_for(playlist_id).await?.is_some() {
        return Ok(());
    }
    // `createPrimaryProfile()` needs an Xtream source with a config
    let Some(config) = row.xtream_config.as_ref().filter(|config| json::truthy(config)) else {
        return Ok(());
    };
    if !row.xtream.unwrap_or(false) {
        return Ok(());
    }
    let account = config_account(config);
    create_primary_profile(playlist_id, &row, account).await
}

/// The account in a playlist's `xtream_config`: `url ?? server`, `username`, `password`.
fn config_account(config: &Value) -> Account {
    let field = |key: &str| config.get(key).filter(|value| !value.is_null()).map(json::to_string);
    Account {
        server: field("url").or_else(|| field("server")).unwrap_or_default(),
        username: field("username").unwrap_or_default(),
        password: field("password").unwrap_or_default(),
    }
}

/// `ProfileService::syncPrimaryProfile()`.
async fn sync_primary_profile(playlist_id: i64, row: &PlaylistRow) -> laravel::Result<()> {
    // M3U playlists own their primary; a stale config from a type switch must not overwrite it
    let Some(config) = row.xtream_config.as_ref().filter(|config| json::truthy(config)) else {
        return Ok(());
    };
    if !row.xtream.unwrap_or(false) {
        return Ok(());
    }
    let account = config_account(config);
    let Some(primary) = PlaylistProfile::primary_for(playlist_id).await? else {
        return create_primary_profile(playlist_id, row, account).await;
    };
    if primary.url.as_deref() == Some(account.server.as_str())
        && primary.username.as_deref() == Some(account.username.as_str())
        && primary.password.as_deref() == Some(account.password.as_str())
    {
        return Ok(());
    }
    // The stored provider info (and an expiry auto-disable) belonged to the previous account
    let had_info = primary.provider_info.is_some();
    db::table("playlist_profiles")
        .filter(col("id").eq(primary.id))
        .update(
            Values::new()
                .set("url", account.server)
                .set("username", account.username)
                .set("password", account.password)
                .set("enabled", true)
                .set("provider_info", None::<Value>)
                .set("provider_info_updated_at", None::<Timestamp>)
                .set("updated_at", app_time::now(&timezone().await?)),
        )
        .await?;
    if had_info {
        php_cache::forget_many(&[format!("playlist_profile:{}:provider_info", primary.id)]).await;
    }
    // Fetch the new account's info, which also re-applies the expiry check
    queue_refresh(primary.id).await?;
    tracing::info!(
        playlist_id,
        profile_id = primary.id,
        "Synced primary profile credentials to playlist xtream_config"
    );
    Ok(())
}

/// `ProfileService::createPrimaryProfile()`: the account's own connection limit when its
/// credentials work, then its provider info.
async fn create_primary_profile(playlist_id: i64, row: &PlaylistRow, account: Account) -> laravel::Result<()> {
    // `testCredentials()`: the config alone, with the playlist's request settings
    let max_streams = if [&account.server, &account.username, &account.password]
        .iter()
        .any(|field| crate::support::strings::falsy(field))
    {
        1
    } else {
        match xtream_connection::connection_with(playlist_id, Some(account.clone())).await? {
            Some(mut xtream) => {
                xtream.fallback_urls.clear();
                let limited = xtream_connection::is_rate_limited(&xtream).await;
                let outcome = xtream_account::user_info(xtream, 5, limited).await;
                match outcome.info.as_ref().and_then(|info| info.get("user_info")) {
                    Some(user_info) if !user_info.is_null() => user_info
                        .get("max_connections")
                        .filter(|value| !value.is_null())
                        .map_or(1, json::int),
                    _ => 1,
                }
            }
            None => 1,
        }
    };
    let now = app_time::now(&timezone().await?);
    let profile_id: i64 = db::table("playlist_profiles")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", row.user_id)
                .set("name", "Primary Account")
                .set("url", account.server)
                .set("username", account.username)
                .set("password", account.password)
                .set("max_streams", max_streams)
                .set("priority", 0)
                .set("enabled", true)
                .set("is_primary", true)
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;

    // `refreshProfile()`
    let Some(profile) = PlaylistProfile::query()
        .filter(PlaylistProfile::id.eq(profile_id))
        .first()
        .await?
    else {
        return Ok(());
    };
    if let Some(xtream) = profile_connection(&profile).await? {
        let limited = xtream_connection::is_rate_limited(&xtream).await;
        let outcome = xtream_account::user_info(xtream, 5, limited).await;
        if outcome.info.is_some() {
            store_provider_info(
                &profile,
                outcome.info.as_ref().unwrap_or(&Value::Null),
                &timezone().await?,
            )
            .await?;
        }
    }
    Ok(())
}

/// `RefreshPlaylistProfiles::profileXtream()`: the profile's account on its playlist's
/// connection, or `None` when it has none.
async fn profile_connection(profile: &PlaylistProfile) -> laravel::Result<Option<crate::media::vod_metadata::Xtream>> {
    let Some(row) = playlist(profile.playlist_id).await? else {
        return Ok(None);
    };
    if !row.xtream.unwrap_or(false) {
        return Ok(None);
    }
    // `getXtreamConfigAttribute()`
    let Some(config) = row.xtream_config.as_ref().filter(|config| json::truthy(config)) else {
        tracing::warn!("Cannot refresh profile {}: no xtream config", profile.id);
        return Ok(None);
    };
    let base = config_account(config);
    let server = profile.url.clone().unwrap_or(base.server);
    if server.is_empty() || server == "0" {
        tracing::warn!("Cannot refresh profile {}: no xtream config", profile.id);
        return Ok(None);
    }
    let account = Account {
        server,
        username: profile.username.clone().unwrap_or_default(),
        password: profile.password.clone().unwrap_or_default(),
    };
    xtream_connection::connection_with(profile.playlist_id, Some(account)).await
}

/// `RefreshPlaylistProfiles::dispatch(profileId: $id)`: the profile's account call queued.
pub async fn queue_refresh(profile_id: i64) -> laravel::Result<()> {
    let Some(profile) = PlaylistProfile::query()
        .filter(PlaylistProfile::id.eq(profile_id))
        .first()
        .await?
    else {
        return Ok(());
    };
    let Some(xtream) = profile_connection(&profile).await? else {
        return Ok(());
    };
    let rate_limited = xtream_connection::is_rate_limited(&xtream).await;
    crate::jobs::RefreshPlaylistProfiles {
        profiles: vec![ProfileCall {
            profile_id,
            xtream: Some(xtream),
            rate_limited,
        }],
        pause: false,
        context: Value::Null,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `app:refresh-playlist-profiles` without options (`RefreshPlaylistProfiles::dispatch()`):
/// every profile of the Xtream playlists with profiles on, refreshed in one job that pauses
/// after each. A profile without an account is sent too, as PHP sends it. Returns whether it
/// queued the job.
pub async fn queue_refresh_all() -> laravel::Result<bool> {
    let playlist_ids: Vec<i64> = db::table("playlists")
        .filter(col("profiles_enabled").eq(true) & col("xtream").eq(true))
        .order_by(col("id").asc())
        .pluck("id")
        .await?;
    let mut calls = Vec::new();
    for playlist_id in playlist_ids {
        let profiles = PlaylistProfile::query()
            .filter(PlaylistProfile::playlist_id.eq(playlist_id))
            .order_by(PlaylistProfile::id.asc())
            .get()
            .await?;
        for profile in profiles {
            let xtream = profile_connection(&profile).await?;
            let rate_limited = match &xtream {
                Some(xtream) => xtream_connection::is_rate_limited(xtream).await,
                None => false,
            };
            calls.push(ProfileCall {
                profile_id: profile.id,
                xtream,
                rate_limited,
            });
        }
    }
    if calls.is_empty() {
        return Ok(false);
    }
    crate::jobs::RefreshPlaylistProfiles {
        profiles: calls,
        pause: true,
        context: Value::Null,
    }
    .dispatch()
    .await?;
    Ok(true)
}

/// What `ProfileService::testCredentials()` learned of a working account.
#[derive(Debug)]
pub struct CredentialTest {
    pub status: String,
    pub max_connections: i64,
    pub active_cons: i64,
    /// `Y-m-d`, in the editor's timezone.
    pub exp_date: Option<String>,
}

/// `ProfileService::testCredentials()`: the account's `userInfo()` (5 seconds, the given
/// request settings and no failover), or why it failed.
pub async fn test_credentials(
    xtream: crate::media::vod_metadata::Xtream,
) -> laravel::Result<Result<CredentialTest, String>> {
    if [&xtream.server, &xtream.username, &xtream.password]
        .iter()
        .any(|field| field.is_empty())
    {
        return Ok(Err(
            "Missing required credentials (url, username, or password)".to_owned()
        ));
    }
    let limited = xtream_connection::is_rate_limited(&xtream).await;
    let outcome = xtream_account::user_info(xtream.clone(), 5, limited).await;
    if outcome.cooldown_started {
        xtream_connection::start_rate_limit_cooldown(&xtream).await;
    }
    let user_info = outcome
        .info
        .as_ref()
        .and_then(|info| info.get("user_info"))
        .filter(|user_info| !user_info.is_null());
    let Some(user_info) = user_info else {
        return Ok(Err(outcome
            .error
            .unwrap_or_else(|| "Invalid credentials or provider unavailable".to_owned())));
    };
    let field = |key: &str| user_info.get(key).filter(|value| !value.is_null());
    let exp_date = match field("exp_date") {
        Some(expiry) => {
            let timezone = timezone().await?;
            Timestamp::from_second(json::int(expiry))
                .ok()
                .map(|at| crate::support::php_date_format::format(&at.to_zoned_datetime(timezone), "Y-m-d"))
        }
        None => None,
    };
    Ok(Ok(CredentialTest {
        status: field("status").map_or_else(|| "Unknown".to_owned(), json::to_string),
        max_connections: field("max_connections").map_or(1, json::int),
        active_cons: field("active_cons").map_or(0, json::int),
        exp_date,
    }))
}

/// `ProfileService::ensureM3uPrimaryProfile()`: an M3U playlist with profiles on gets its
/// primary profile (from its URL's account), which follows the URL's account when it carries
/// one, and takes `max_streams` when given.
pub async fn ensure_m3u_primary_profile(
    playlist: &crate::models::Playlist,
    max_streams: Option<i64>,
) -> laravel::Result<()> {
    if playlist.xtream || !playlist.profiles_enabled {
        return Ok(());
    }
    let now = app_time::now(&timezone().await?);
    let credentials = PlaylistProfile::parse_m3u_url_credentials(playlist.url.as_deref());
    let primary = match PlaylistProfile::primary_for(playlist.id).await? {
        Some(primary) => primary,
        // `createM3uPrimaryProfile()`
        None => {
            let id: i64 = db::table("playlist_profiles")
                .insert_get_id(
                    Values::new()
                        .set("playlist_id", playlist.id)
                        .set("user_id", playlist.user_id)
                        .set("name", "Primary Account")
                        .set("url", credentials.as_ref().map(|account| account.url.clone()))
                        .set(
                            "username",
                            credentials
                                .as_ref()
                                .map_or_else(String::new, |account| account.username.clone()),
                        )
                        .set(
                            "password",
                            credentials
                                .as_ref()
                                .map_or_else(String::new, |account| account.password.clone()),
                        )
                        .set("max_streams", 1)
                        .set("priority", 0)
                        .set("enabled", true)
                        .set("is_primary", true)
                        .set("created_at", now)
                        .set("updated_at", now),
                    "id",
                )
                .await?;
            PlaylistProfile::query()
                .find(id)
                .await?
                .ok_or_else(|| laravel::Error::msg("The primary profile was not saved"))?
        }
    };
    let mut updates = Values::new();
    let mut changed = false;
    if let Some(account) = credentials
        && (primary.url.as_deref() != Some(account.url.as_str())
            || primary.username.as_deref() != Some(account.username.as_str())
            || primary.password.as_deref() != Some(account.password.as_str()))
    {
        updates = updates
            .set("url", account.url)
            .set("username", account.username)
            .set("password", account.password);
        changed = true;
    }
    if let Some(max) = max_streams.filter(|max| *max >= 1)
        && primary.max_streams.map(i64::from) != Some(max)
    {
        updates = updates.set("max_streams", max);
        changed = true;
    }
    if changed {
        db::table("playlist_profiles")
            .filter(col("id").eq(primary.id))
            .update(updates.set("updated_at", now))
            .await?;
        tracing::info!(
            playlist_id = playlist.id,
            profile_id = primary.id,
            "Synced M3U primary profile from playlist form"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_expiry_like_php() {
        let utc = TimeZone::UTC;
        let at = |value: Value| expires_at(Some(&json!({"user_info": {"exp_date": value}})), &utc);
        assert_eq!(at(json!("1767225600")), Timestamp::from_second(1_767_225_600).ok());
        assert_eq!(at(json!(0)), None);
        assert_eq!(at(json!("")), None);
        assert_eq!(at(json!(null)), None);
        assert_eq!(at(json!("2026-01-01")), Timestamp::from_second(1_767_225_600).ok());
        assert_eq!(
            at(json!("2026-01-01 00:00:00")),
            Timestamp::from_second(1_767_225_600).ok()
        );
        assert_eq!(at(json!("unlimited")), None);
    }

    fn change(is_primary: bool, enabled: bool, user_info: Value, now: Timestamp) -> Option<bool> {
        let info = json!({"user_info": user_info, "server_info": []});
        let state = Expiry {
            is_primary,
            enabled,
            provider_info: Some(&info),
        };
        expiry_change(&state, now, &TimeZone::UTC)
    }

    /// `RefreshPlaylistProfilesPrimaryReenableTest`'s cases.
    #[test]
    fn re_enables_and_disables_on_expiry_like_php() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let active =
            |exp: i64| json!({"auth": 1, "status": "Active", "exp_date": exp.to_string(), "max_connections": "2"});
        let month = 30 * 86_400;

        // An auto-disabled primary comes back once the account is no longer expired
        assert_eq!(change(true, false, active(1_800_000_000 + month), now), Some(true));
        // An expired primary is disabled, and stays so
        assert_eq!(change(true, true, active(1_800_000_000 - 86_400), now), Some(false));
        assert_eq!(change(true, false, active(1_800_000_000 - 86_400), now), None);
        // An additional profile the user disabled stays disabled
        assert_eq!(change(false, false, active(1_800_000_000 + month), now), None);
        // An unlimited account (exp_date 0) brings back a primary older releases disabled
        assert_eq!(change(true, false, active(0), now), Some(true));
        // No exp_date, but not authenticated or banned: the primary stays disabled
        assert_eq!(change(true, false, json!({"auth": 0}), now), None);
        assert_eq!(change(true, false, json!({"auth": 1, "status": "Banned"}), now), None);
    }

    #[test]
    fn reads_an_active_account_like_php() {
        assert!(reports_active_account(Some(
            &json!({"user_info": {"auth": 1, "status": "Active"}})
        )));
        assert!(reports_active_account(Some(&json!({"user_info": {"auth": "1"}}))));
        assert!(!reports_active_account(Some(
            &json!({"user_info": {"auth": 1, "status": "Expired"}})
        )));
        assert!(!reports_active_account(Some(&json!({"user_info": {"auth": 0}}))));
        assert!(!reports_active_account(None));
    }
}
