//! Provider profiles (`PlaylistProfile`, `ProfileService` and
//! `ProviderProfileRedirectService`): the accounts a pooled playlist streams through, the
//! Redis bookkeeping that reserves their slots, and Redirect mode's assignments.
//!
//! The keys, values and selection lock are the editor's, so a slot reserved by either app
//! is seen by the other.

use std::collections::HashMap;

use laravel::model::model;
use laravel::redis;
use serde_json::{Value, json};

use super::client;
use super::playlist::Pool;
use crate::support::json as php;
use crate::support::php_cache::{self, CacheLock};

/// `STREAM_TRACKING_TTL`.
const STREAM_TRACKING_TTL: i64 = 86_400;
/// `CHANNEL_STREAM_PENDING_TTL`.
const CHANNEL_STREAM_PENDING_TTL: i64 = 30;
/// `CLIENT_AFFINITY_TTL`.
const CLIENT_AFFINITY_TTL: i64 = 86_400;
/// `PROFILE_LOCK_TIMEOUT` (and Redirect mode's `LOCK_TIMEOUT_SECONDS`).
const PROFILE_LOCK_TIMEOUT: u64 = 2;

/// The editor's `playlist_profiles` table.
#[model(table = "playlist_profiles")]
pub struct PlaylistProfile {
    pub id: i64,
    pub playlist_id: i64,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub max_streams: Option<i32>,
    pub priority: Option<i32>,
    pub enabled: bool,
    pub is_primary: bool,
    pub provider_info: Option<Value>,
    pub url: Option<String>,
}

impl PlaylistProfile {
    /// `$playlist->enabledProfiles()` (`where enabled order by priority`), without `exclude`.
    pub async fn enabled_for(playlist_id: i64, exclude: Option<i64>) -> laravel::Result<Vec<Self>> {
        let mut filter = Self::playlist_id.eq(playlist_id) & Self::enabled.eq(true);
        if let Some(exclude) = exclude {
            filter &= Self::id.ne(exclude);
        }
        Self::query().filter(filter).order_by(Self::priority).get().await
    }

    /// `$playlist->primaryProfile()`.
    pub async fn primary_for(playlist_id: i64) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::playlist_id.eq(playlist_id) & Self::is_primary.eq(true))
            .first()
            .await
    }

    /// The `provider_info` accessor: the cached copy, else the column (cached for a minute
    /// when not empty).
    pub async fn cached_provider_info(&self) -> Value {
        let key = format!("playlist_profile:{}:provider_info", self.id);
        if let Some(cached) = php_cache::get(&key).await {
            return cached;
        }
        let stored = match &self.provider_info {
            Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
            Some(value) => value.clone(),
            None => json!([]),
        };
        if php::truthy(&stored) {
            php_cache::put(&key, &stored, 60).await;
        }
        stored
    }

    /// `effective_max_streams`: the profile's own limit capped by the provider's, else the
    /// provider's, else 1.
    pub async fn effective_max_streams(&self) -> i64 {
        let info = self.cached_provider_info().await;
        let provider_max = info
            .get("user_info")
            .and_then(|user| user.get("max_connections"))
            .filter(|max| !max.is_null() && php::truthy(&info))
            .map(php::int);
        match self.max_streams.filter(|max| *max > 0) {
            Some(own) => provider_max.map_or(i64::from(own), |provider| i64::from(own).min(provider)),
            None => provider_max.unwrap_or(1),
        }
    }
}

/// An account in an M3U URL: its provider's base URL, username and password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct M3uCredentials {
    pub url: String,
    pub username: String,
    pub password: String,
}

impl PlaylistProfile {
    /// `parseM3uUrlCredentials()`: the account in a provider's M3U URL, from its `username` and
    /// `password` query (`get.php?username=..`) or its path (`/playlist/USER/PASS/m3u_plus`,
    /// `/USER/PASS/playlist.m3u8`).
    pub fn parse_m3u_url_credentials(url: Option<&str>) -> Option<M3uCredentials> {
        static URL: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^(https?://[^/?#]+)([^?#]*)(?:\?([^#]*))?").unwrap());
        static PREFIXED: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^/(?:playlist|live)/([^/]+)/([^/]+)/[^/]+$").unwrap());
        static BARE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)^/([^/]+)/([^/]+)/(?:playlist\.)?m3u(?:8|_plus)?$").unwrap()
        });
        let url = url.unwrap_or_default().trim();
        let captures = URL.captures(url)?;
        let base = captures[1].to_owned();
        let path = captures.get(2).map_or("", |path| path.as_str());
        // `parse_str()`: the last of a repeated key wins
        let query = captures.get(3).map_or("", |query| query.as_str());
        let mut username = None;
        let mut password = None;
        if let Ok(parsed) = laravel::http::client::reqwest::Url::parse(&format!("http://query.invalid/?{query}")) {
            for (key, value) in parsed.query_pairs() {
                match key.as_ref() {
                    "username" => username = Some(value.into_owned()),
                    "password" => password = Some(value.into_owned()),
                    _ => {}
                }
            }
        }
        let filled = |value: &Option<String>| value.as_ref().is_some_and(|value| !value.trim().is_empty());
        if filled(&username) && filled(&password) {
            return Some(M3uCredentials {
                url: base,
                username: username.unwrap_or_default(),
                password: password.unwrap_or_default(),
            });
        }
        // The bare shape's `(?!(?:playlist|live)/)`: those prefixes are the other shape's
        let account = PREFIXED.captures(path).or_else(|| {
            BARE.captures(path).filter(|matched| {
                let first = matched[1].to_lowercase();
                first != "playlist" && first != "live"
            })
        })?;
        Some(M3uCredentials {
            url: base,
            username: account[1].to_owned(),
            password: account[2].to_owned(),
        })
    }

    /// `providerBaseUrl()`: the URL without its query or a trailing file segment (`get.php`,
    /// `list.m3u8`), path prefixes kept.
    pub fn provider_base_url(url: &str) -> String {
        static QUERY: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"[?#].*$").unwrap());
        static FILE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^(https?://[^/]+)(/.*?)?/[^/]*\.[^/]*$").unwrap());
        let url = QUERY.replace(url.trim(), "");
        FILE.replace(&url, "$1$2").trim_end_matches('/').to_owned()
    }

    /// `normalizeM3uProfileInput()`: an M3U profile's URL as its provider's base, with the
    /// username and password a pasted M3U URL carries filling those left blank (or unchanged
    /// from `existing`).
    pub fn normalize_m3u_input(
        url: Option<String>,
        username: Option<String>,
        password: Option<String>,
        existing: Option<&PlaylistProfile>,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let trimmed = url.as_deref().unwrap_or_default().trim().to_owned();
        if trimmed.is_empty() {
            return (url, username, password);
        }
        let Some(credentials) = Self::parse_m3u_url_credentials(Some(&trimmed)) else {
            return (Some(Self::provider_base_url(&trimmed)), username, password);
        };
        let pick = |entered: Option<String>, stored: Option<&Option<String>>, parsed: String| {
            let blank = entered.as_deref().is_none_or(|value| value.trim().is_empty());
            let unchanged = stored.is_some_and(|stored| *stored == entered);
            if blank || unchanged { Some(parsed) } else { entered }
        };
        (
            Some(credentials.url),
            pick(
                username,
                existing.map(|profile| &profile.username),
                credentials.username,
            ),
            pick(
                password,
                existing.map(|profile| &profile.password),
                credentials.password,
            ),
        )
    }
}

/// `ProfileService::getPoolStatus()`'s counts: each profile's active streams, by id.
pub async fn pool_counts(pool: &Pool, profiles: &[PlaylistProfile]) -> HashMap<String, i64> {
    if pool.uses_profile_redirect() {
        // Redirected streams never reach m3u-proxy; count them the way Redirect mode does
        let base = fetch_base_counts(pool, profiles, false).await;
        connection_counts(pool, profiles, &base, None).await
    } else {
        let ids: Vec<String> = profiles.iter().map(|profile| profile.id.to_string()).collect();
        client::counts_by_metadata("provider_profile_id", &ids)
            .await
            .into_iter()
            .collect()
    }
}

/// A key on the editor's default Redis connection (`Redis::` facade): its prefix, then `name`.
fn redis_key(name: &str) -> String {
    let prefix = crate::config::editor()
        .redis_prefix
        .unwrap_or_else(|| "m3u_editor_database_".into());
    format!("{prefix}{name}")
}

fn profile_streams_key(profile_id: i64) -> String {
    redis_key(&format!("playlist_profile:{profile_id}:streams"))
}

fn channel_stream_key(channel_id: i64, playlist_uuid: &str, stream_type: &str) -> String {
    redis_key(&format!("{stream_type}_stream:{channel_id}:{playlist_uuid}"))
}

fn stream_channel_key(stream_id: &str) -> String {
    redis_key(&format!("stream:{stream_id}:channel"))
}

fn affinity_key(client: &str, playlist_id: i64) -> String {
    redis_key(&format!("client_affinity:{client}:{playlist_id}"))
}

/// Runs a Lua script on the default connection.
async fn script<T: redis::client::FromRedisValue + Send + 'static>(
    body: &str,
    keys: &[String],
    args: &[String],
) -> laravel::Result<T> {
    let connection = redis::default_connection()?;
    let mut call = connection.eval(body);
    for key in keys {
        call = call.key(key);
    }
    for arg in args {
        call = call.arg(arg);
    }
    call.await
}

/// `buildClientIdentifier()`: `{ip}:{username}`, the IP alone, or none without one.
pub fn client_identifier(ip: Option<&str>, username: Option<&str>) -> Option<String> {
    let ip = ip?;
    Some(match username {
        Some(username) => format!("{ip}:{username}"),
        None => ip.to_owned(),
    })
}

/// `getClientAffinity()`: refreshes the key's lifetime when read.
async fn client_affinity(client: &str, playlist_id: i64) -> Option<i64> {
    let value: Option<String> = script(
        "local value = redis.call('get', KEYS[1]) if value then redis.call('expire', KEYS[1], ARGV[1]) end return value",
        &[affinity_key(client, playlist_id)],
        &[CLIENT_AFFINITY_TTL.to_string()],
    )
    .await
    .ok()?;
    value.map(|value| crate::support::numbers::int(&value))
}

/// `storeClientAffinity()`.
pub async fn store_client_affinity(client: &str, playlist_id: i64, profile_id: i64) {
    let stored: laravel::Result<()> = script(
        "redis.call('setex', KEYS[1], ARGV[1], ARGV[2])",
        &[affinity_key(client, playlist_id)],
        &[CLIENT_AFFINITY_TTL.to_string(), profile_id.to_string()],
    )
    .await;
    if let Err(error) = stored {
        tracing::warn!("Failed to store client affinity: {error}");
    }
}

/// `countPendingReservations()`.
async fn pending_reservations(profile_id: i64) -> i64 {
    script(
        "local count = 0 for _, id in ipairs(redis.call('smembers', KEYS[1])) do \
         if string.sub(id, 1, 12) == 'reservation:' then count = count + 1 end end return count",
        &[profile_streams_key(profile_id)],
        &[],
    )
    .await
    .unwrap_or(0)
}

/// `selectProfile()`: the client's affinity profile while it has room, else the first
/// profile (by priority) with room, else (forced) the least loaded.
pub async fn select_profile(
    pool: &Pool,
    profiles: &[PlaylistProfile],
    force_select: bool,
    client: Option<&str>,
    counts: &HashMap<String, i64>,
) -> Option<PlaylistProfile> {
    if !pool.profiles_enabled {
        return None;
    }
    let count_of = |profile: &PlaylistProfile| counts.get(&profile.id.to_string()).copied().unwrap_or(0);

    if let Some(client) = client
        && pool.enable_provider_affinity
        && let Some(affinity_id) = client_affinity(client, pool.id).await
        && let Some(profile) = profiles.iter().find(|profile| profile.id == affinity_id)
    {
        let count = count_of(profile) + pending_reservations(profile.id).await;
        if count < profile.effective_max_streams().await {
            return Some(profile.clone());
        }
        tracing::info!(
            profile_id = profile.id,
            "Affinity profile at capacity, selecting next available"
        );
    }

    let mut loads = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let count = count_of(profile) + pending_reservations(profile.id).await;
        loads.push(count);
        if count < profile.effective_max_streams().await {
            return Some(profile.clone());
        }
    }

    if force_select && !profiles.is_empty() {
        // `sortBy()` is stable: the first of the least loaded
        let best = (0..profiles.len()).min_by_key(|index| loads[*index])?;
        return Some(profiles[best].clone());
    }

    tracing::warn!(
        playlist_id = pool.id,
        "No profiles with capacity available for playlist"
    );
    None
}

/// `selectAndReserveProfile()`: a profile with a slot reserved under a new reservation id,
/// or none (no room, the lock timed out, or the channel is already being opened).
pub async fn select_and_reserve(
    pool: &Pool,
    channel: Option<(i64, &str)>,
    force_select: bool,
    client: Option<&str>,
    stream_type: &str,
) -> laravel::Result<Option<(PlaylistProfile, String)>> {
    if !pool.profiles_enabled {
        return Ok(None);
    }
    let profiles = PlaylistProfile::enabled_for(pool.id, None).await?;

    // Network counts before the lock; the lock only guards the Redis bookkeeping
    let redirect_base = if pool.uses_profile_redirect() {
        Some(fetch_base_counts(pool, &profiles, true).await)
    } else {
        None
    };
    let mut counts: HashMap<String, i64> = if redirect_base.is_none() {
        let ids: Vec<String> = profiles.iter().map(|profile| profile.id.to_string()).collect();
        client::counts_by_metadata("provider_profile_id", &ids)
            .await
            .into_iter()
            .collect()
    } else {
        HashMap::new()
    };

    let reservation = format!("reservation:{}", random_hex());
    let Some(lock) = CacheLock::block(
        &format!("profile_select_lock:playlist:{}", pool.id),
        PROFILE_LOCK_TIMEOUT,
        PROFILE_LOCK_TIMEOUT,
    )
    .await
    else {
        tracing::warn!(playlist_id = pool.id, "Timed out waiting for profile selection lock");
        return Ok(None);
    };

    let selected = async {
        if let Some((channel_id, uuid)) = channel {
            let exists: i64 = script(
                "return redis.call('exists', KEYS[1])",
                &[channel_stream_key(channel_id, uuid, stream_type)],
                &[],
            )
            .await?;
            if exists > 0 {
                return Ok::<_, laravel::Error>(None);
            }
        }
        if let Some(base) = &redirect_base {
            counts = connection_counts(pool, &profiles, base, None).await;
        }
        let Some(profile) = select_profile(pool, &profiles, force_select, client, &counts).await else {
            return Ok(None);
        };
        increment_connections(profile.id, &reservation).await;
        if redirect_base.is_some() {
            record_proxy_stream(profile.id, &reservation).await;
        }
        if let Some((channel_id, uuid)) = channel {
            let () = script(
                "redis.call('setex', KEYS[1], ARGV[1], ARGV[2]) redis.call('setex', KEYS[2], ARGV[1], ARGV[3])",
                &[
                    channel_stream_key(channel_id, uuid, stream_type),
                    stream_channel_key(&reservation),
                ],
                &[
                    CHANNEL_STREAM_PENDING_TTL.to_string(),
                    reservation.clone(),
                    format!("{stream_type}:{channel_id}:{uuid}"),
                ],
            )
            .await?;
        }
        if let Some(client) = client
            && pool.enable_provider_affinity
        {
            store_client_affinity(client, pool.id, profile.id).await;
        }
        Ok(Some((profile, reservation.clone())))
    }
    .await;
    lock.release().await;

    match selected {
        Ok(selected) => Ok(selected),
        Err(error) => {
            tracing::error!(playlist_id = pool.id, "Error in selectAndReserveProfile: {error}");
            Ok(None)
        }
    }
}

/// `bin2hex(random_bytes(8))`.
fn random_hex() -> String {
    laravel::str::uuid().to_string().replace('-', "")[..16].to_owned()
}

/// `incrementConnections()`.
async fn increment_connections(profile_id: i64, stream_id: &str) {
    let tracked: laravel::Result<()> = script(
        "redis.call('sadd', KEYS[1], ARGV[1]) redis.call('expire', KEYS[1], ARGV[2])",
        &[profile_streams_key(profile_id)],
        &[stream_id.to_owned(), STREAM_TRACKING_TTL.to_string()],
    )
    .await;
    if let Err(error) = tracked {
        tracing::error!("Failed to track stream for profile {profile_id}: {error}");
    }
}

/// `finalizeReservation()`: the reservation becomes the real stream, and the channel's
/// mapping points at it.
pub async fn finalize_reservation(
    profile_id: i64,
    reservation: &str,
    stream_id: &str,
    channel: Option<(i64, &str)>,
    stream_type: &str,
) {
    let mut keys = vec![profile_streams_key(profile_id)];
    let mut args = vec![
        reservation.to_owned(),
        stream_id.to_owned(),
        STREAM_TRACKING_TTL.to_string(),
    ];
    let mut body = String::from(
        "redis.call('srem', KEYS[1], ARGV[1]) redis.call('sadd', KEYS[1], ARGV[2]) redis.call('expire', KEYS[1], ARGV[3]) ",
    );
    if let Some((channel_id, uuid)) = channel {
        keys.push(channel_stream_key(channel_id, uuid, stream_type));
        keys.push(stream_channel_key(reservation));
        keys.push(stream_channel_key(stream_id));
        args.push(format!("{stream_type}:{channel_id}:{uuid}"));
        body.push_str(
            "redis.call('set', KEYS[2], ARGV[2]) redis.call('expire', KEYS[2], ARGV[3]) \
             redis.call('del', KEYS[3]) redis.call('set', KEYS[4], ARGV[4]) redis.call('expire', KEYS[4], ARGV[3])",
        );
    }
    let finalized: laravel::Result<()> = script(&body, &keys, &args).await;
    if let Err(error) = finalized {
        tracing::error!("Failed to finalize reservation for profile {profile_id}: {error}");
    }
}

/// `cancelReservation()` (`decrementConnections()`): forgets the slot, and the channel's
/// mapping while it still points at it.
pub async fn cancel_reservation(profile_id: i64, reservation: &str) {
    let cleaned: laravel::Result<()> = script(
        "local value = redis.call('get', KEYS[2]) \
         redis.call('srem', KEYS[1], ARGV[1]) redis.call('del', KEYS[2]) \
         if value then \
           local stream_type, channel, uuid = nil, nil, nil \
           local first = string.find(value, ':', 1, true) \
           local second = first and string.find(value, ':', first + 1, true) \
           if second then \
             stream_type = string.sub(value, 1, first - 1) channel = string.sub(value, first + 1, second - 1) uuid = string.sub(value, second + 1) \
           elseif first then \
             stream_type = 'channel' channel = string.sub(value, 1, first - 1) uuid = string.sub(value, first + 1) \
           end \
           if stream_type then \
             local key = ARGV[2] .. stream_type .. '_stream:' .. (tonumber(channel) and math.floor(tonumber(channel)) or 0) .. ':' .. uuid \
             if redis.call('get', key) == ARGV[1] then redis.call('del', key) end \
           end \
         end",
        &[profile_streams_key(profile_id), stream_channel_key(reservation)],
        &[reservation.to_owned(), redis_key("")],
    )
    .await;
    if let Err(error) = cleaned {
        tracing::error!("Failed to clean up stream for profile {profile_id}: {error}");
    }
}

/// `decrementConnections()`: the stream leaves the profile's set and its reverse key goes;
/// the channel's stream key goes too while it still names this stream (a newer stream on a
/// quick channel switch keeps its own).
pub async fn decrement_connections(profile: &PlaylistProfile, stream_id: &str) {
    let channel_value: laravel::Result<Option<String>> = script(
        "return redis.call('get', KEYS[1])",
        &[stream_channel_key(stream_id)],
        &[],
    )
    .await;
    let outcome: laravel::Result<()> = async {
        let channel_value = channel_value?;
        script::<()>(
            "redis.call('srem', KEYS[1], ARGV[1]) redis.call('del', KEYS[2])",
            &[profile_streams_key(profile.id), stream_channel_key(stream_id)],
            &[stream_id.to_owned()],
        )
        .await?;
        // `{streamType}:{channelId}:{playlistUuid}`, or the legacy `{channelId}:{playlistUuid}`
        let coordinates = channel_value.and_then(|value| {
            let parts: Vec<&str> = value.splitn(3, ':').collect();
            match parts.as_slice() {
                [kind, channel, uuid] => Some(((*kind).to_owned(), (*channel).to_owned(), (*uuid).to_owned())),
                [channel, uuid] => Some(("channel".to_owned(), (*channel).to_owned(), (*uuid).to_owned())),
                _ => None,
            }
        });
        if let Some((kind, channel, uuid)) = coordinates {
            let key = channel_stream_key(php::int(&Value::String(channel)), &uuid, &kind);
            script::<()>(
                "if redis.call('get', KEYS[1]) == ARGV[1] then redis.call('del', KEYS[1]) end",
                &[key],
                &[stream_id.to_owned()],
            )
            .await?;
        }
        Ok(())
    }
    .await;
    match outcome {
        Ok(()) => tracing::info!(
            profile_id = profile.id,
            profile_name = profile.name.as_deref().unwrap_or(""),
            stream_id,
            "Cleaned up stream tracking for profile"
        ),
        Err(error) => tracing::error!(
            stream_id,
            "Failed to clean up stream for profile {}: {error}",
            profile.id
        ),
    }
}

/// `isChannelStreamActive()`: an active stream or a pending reservation.
pub async fn is_channel_stream_active(channel_id: i64, playlist_uuid: &str, stream_type: &str) -> bool {
    script::<i64>(
        "return redis.call('exists', KEYS[1])",
        &[channel_stream_key(channel_id, playlist_uuid, stream_type)],
        &[],
    )
    .await
    .is_ok_and(|exists| exists > 0)
}

/// `clearChannelStreamMapping()`.
pub async fn clear_channel_stream_mapping(channel_id: i64, playlist_uuid: &str, stream_type: &str) {
    let _: laravel::Result<()> = script(
        "redis.call('del', KEYS[1])",
        &[channel_stream_key(channel_id, playlist_uuid, stream_type)],
        &[],
    )
    .await;
}

// Redirect mode (`ProviderProfileRedirectService`)

/// `PROVIDER_REPORT_LAG_SECONDS`.
const PROVIDER_REPORT_LAG_SECONDS: i64 = 15;
/// `OWN_STREAM_REPLACE_WINDOW_SECONDS`.
const OWN_STREAM_REPLACE_WINDOW_SECONDS: i64 = 1800;
/// `ASSIGNMENT_RETENTION_SECONDS`.
const ASSIGNMENT_RETENTION_SECONDS: i64 = 86_400;
/// `PROXY_STREAM_MEMBER_PREFIX`.
const PROXY_STREAM_MEMBER_PREFIX: &str = "proxy:";
/// `POLL_TIMEOUT_SECONDS`.
const POLL_TIMEOUT_SECONDS: i64 = 3;

fn assignments_key(profile_id: i64) -> String {
    redis_key(&format!("profile_redirect:{profile_id}:assignments"))
}

/// A profile's network count: the provider's `active_cons` and when it was polled, or the
/// proxy's count (no poll time). A null count means the poll failed.
#[derive(Debug, Clone, Copy)]
pub struct BaseCount {
    pub count: Option<i64>,
    pub polled_at: Option<i64>,
}

/// `fetchBaseCounts()`.
pub async fn fetch_base_counts(
    pool: &Pool,
    profiles: &[PlaylistProfile],
    poll_provider: bool,
) -> HashMap<String, BaseCount> {
    if !pool.polls_provider() {
        return proxy_base_counts(profiles).await;
    }
    let cache_seconds = i64::from(pool.profiles_redirect_cache_seconds).max(1);
    let mut counts = HashMap::new();
    for profile in profiles {
        let count = if poll_provider {
            Some(provider_active_connections(pool, profile, cache_seconds).await)
        } else {
            cached_provider_count(profile.id).await
        };
        if let Some(count) = count {
            counts.insert(profile.id.to_string(), count);
        }
    }
    let unpolled: Vec<PlaylistProfile> = profiles
        .iter()
        .filter(|profile| {
            counts
                .get(&profile.id.to_string())
                .is_none_or(|count| count.count.is_none())
        })
        .cloned()
        .collect();
    if !unpolled.is_empty() {
        counts.extend(proxy_base_counts(&unpolled).await);
    }
    counts
}

async fn proxy_base_counts(profiles: &[PlaylistProfile]) -> HashMap<String, BaseCount> {
    let ids: Vec<String> = profiles.iter().map(|profile| profile.id.to_string()).collect();
    client::counts_by_metadata("provider_profile_id", &ids)
        .await
        .into_iter()
        .map(|(id, count)| {
            (
                id,
                BaseCount {
                    count: Some(count),
                    polled_at: None,
                },
            )
        })
        .collect()
}

fn provider_count_key(profile_id: i64) -> String {
    format!("profile_redirect_active_cons:{profile_id}")
}

async fn cached_provider_count(profile_id: i64) -> Option<BaseCount> {
    let cached = php_cache::get(&provider_count_key(profile_id)).await?;
    let map = cached.as_object()?;
    if !map.contains_key("count") {
        return None;
    }
    Some(BaseCount {
        count: map.get("count").filter(|count| !count.is_null()).map(php::int),
        polled_at: map.get("polled_at").filter(|at| !at.is_null()).map(php::int),
    })
}

/// `providerActiveConnections()`: the cached poll, else a new one (cached, failed or not).
async fn provider_active_connections(pool: &Pool, profile: &PlaylistProfile, cache_seconds: i64) -> BaseCount {
    if let Some(cached) = cached_provider_count(profile.id).await {
        return cached;
    }
    let count = poll_provider(pool, profile).await;
    let polled_at = crate::support::app_time::instant().as_second();
    php_cache::put(
        &provider_count_key(profile.id),
        &json!({ "count": count, "polled_at": polled_at }),
        cache_seconds,
    )
    .await;
    BaseCount {
        count,
        polled_at: Some(polled_at),
    }
}

/// `pollProviderActiveConnections()`: one `userInfo()` call with the profile's account.
async fn poll_provider(pool: &Pool, profile: &PlaylistProfile) -> Option<i64> {
    let config = pool.xtream_config.as_ref()?;
    let url = profile
        .url
        .clone()
        .or_else(|| config.get("url").filter(|url| !url.is_null()).map(php::to_string))
        .or_else(|| config.get("server").filter(|url| !url.is_null()).map(php::to_string))?;
    if url.is_empty() {
        return None;
    }
    let xtream = crate::media::vod_metadata::Xtream {
        server: url.trim_end_matches('/').to_owned(),
        username: profile.username.clone().unwrap_or_default(),
        password: profile.password.clone().unwrap_or_default(),
        fallback_urls: Vec::new(),
        user_agent: pool.user_agent.clone().unwrap_or_default(),
        verify_tls: true,
        retry_limit: 1,
        reach_private: crate::support::network_guard::sources_reach_private(pool.user_id)
            .await
            .unwrap_or(false),
    };
    let outcome = crate::playlist::xtream_account::user_info(xtream, POLL_TIMEOUT_SECONDS, false).await;
    let active = outcome
        .info
        .as_ref()
        .and_then(|info| info.get("user_info"))
        .and_then(|user| user.get("active_cons"))
        .filter(|active| php::is_numeric(active));
    if active.is_none() {
        tracing::warn!(
            profile_id = profile.id,
            "Failed to poll provider connections for profile"
        );
    }
    active.map(php::int)
}

/// `assignments()`: client => unix time.
async fn assignments(profile_id: i64) -> Vec<(String, i64)> {
    let raw: Vec<String> = script(
        "return redis.call('hgetall', KEYS[1])",
        &[assignments_key(profile_id)],
        &[],
    )
    .await
    .unwrap_or_default();
    raw.chunks(2)
        .filter_map(|pair| match pair {
            [client, at] => Some((client.clone(), crate::support::numbers::int(at))),
            _ => None,
        })
        .collect()
}

/// `connectionCounts()`: the network counts with the redirects recorded locally.
pub async fn connection_counts(
    pool: &Pool,
    profiles: &[PlaylistProfile],
    base: &HashMap<String, BaseCount>,
    client: Option<&str>,
) -> HashMap<String, i64> {
    let now = crate::support::app_time::instant().as_second();
    let polling = pool.polls_provider();
    let hold_seconds = i64::from(pool.profiles_redirect_hold_seconds).max(1);
    let mut counts = HashMap::new();
    for profile in profiles {
        let key = profile.id.to_string();
        let assigned = assignments(profile.id).await;
        let others: Vec<&(String, i64)> = assigned
            .iter()
            .filter(|(member, _)| Some(member.as_str()) != client)
            .collect();
        let base_count = base.get(&key).and_then(|count| count.count);
        let polled_at = base.get(&key).and_then(|count| count.polled_at);

        if polling && let (Some(base_count), Some(polled_at)) = (base_count, polled_at) {
            let not_yet_reported = polled_at - PROVIDER_REPORT_LAG_SECONDS;
            let recent_others = others.iter().filter(|(_, at)| *at > not_yet_reported).count() as i64;
            let own = client.and_then(|client| assigned.iter().find(|(member, _)| member == client).map(|(_, at)| *at));
            let latest_other = others.iter().map(|(_, at)| *at).max().unwrap_or(0).max(0);
            let replaces_own = own.is_some_and(|own| {
                own > now - OWN_STREAM_REPLACE_WINDOW_SECONDS && own <= not_yet_reported && own >= latest_other
            });
            counts.insert(key, (base_count - i64::from(replaces_own)).max(0) + recent_others);
            continue;
        }

        let held = others
            .iter()
            .filter(|(member, at)| !member.starts_with(PROXY_STREAM_MEMBER_PREFIX) && *at > now - hold_seconds)
            .count() as i64;
        counts.insert(key, base_count.unwrap_or(0) + held);
    }
    counts
}

/// `recordProxyStream()`.
pub async fn record_proxy_stream(profile_id: i64, stream_key: &str) {
    let now = crate::support::app_time::instant().as_second();
    let recorded: laravel::Result<()> = script(
        "redis.call('hset', KEYS[1], ARGV[1], ARGV[2]) redis.call('expire', KEYS[1], ARGV[3])",
        &[assignments_key(profile_id)],
        &[
            format!("{PROXY_STREAM_MEMBER_PREFIX}{stream_key}"),
            now.to_string(),
            ASSIGNMENT_RETENTION_SECONDS.to_string(),
        ],
    )
    .await;
    match recorded {
        Ok(()) => prune_assignments(profile_id, now - ASSIGNMENT_RETENTION_SECONDS).await,
        Err(error) => tracing::warn!(
            profile_id,
            "Failed to record proxied stream for redirect profile: {error}"
        ),
    }
}

async fn prune_assignments(profile_id: i64, older_than: i64) {
    let stale: Vec<String> = assignments(profile_id)
        .await
        .into_iter()
        .filter(|(_, at)| *at <= older_than)
        .map(|(member, _)| member)
        .collect();
    if !stale.is_empty() {
        let _: laravel::Result<()> = script(
            "redis.call('hdel', KEYS[1], unpack(ARGV))",
            &[assignments_key(profile_id)],
            &stale,
        )
        .await;
    }
}

/// `recordAssignment()`: the client moves to this profile.
async fn record_assignment(pool: &Pool, profiles: &[PlaylistProfile], profile_id: i64, client: Option<&str>) {
    let now = crate::support::app_time::instant().as_second();
    let retention = ASSIGNMENT_RETENTION_SECONDS.max(i64::from(pool.profiles_redirect_hold_seconds));
    let member = match client {
        Some(client) => client.to_owned(),
        None => format!("anonymous:{}", random_hex()),
    };
    for other in profiles.iter().filter(|other| other.id != profile_id) {
        let _: laravel::Result<()> = script(
            "redis.call('hdel', KEYS[1], ARGV[1])",
            &[assignments_key(other.id)],
            std::slice::from_ref(&member),
        )
        .await;
    }
    let recorded: laravel::Result<()> = script(
        "redis.call('hset', KEYS[1], ARGV[1], ARGV[2]) redis.call('expire', KEYS[1], ARGV[3])",
        &[assignments_key(profile_id)],
        &[member, now.to_string(), retention.to_string()],
    )
    .await;
    match recorded {
        Ok(()) => prune_assignments(profile_id, now - retention).await,
        Err(error) => tracing::warn!(profile_id, "Failed to record redirect profile assignment: {error}"),
    }
}

/// `assignProfile()`: a profile with room for the client, recorded as its assignment.
pub async fn assign_profile(pool: &Pool, client: Option<&str>) -> laravel::Result<Option<PlaylistProfile>> {
    if !pool.uses_profile_redirect() {
        return Ok(None);
    }
    let profiles = PlaylistProfile::enabled_for(pool.id, None).await?;
    if profiles.is_empty() {
        return Ok(None);
    }
    let base = fetch_base_counts(pool, &profiles, true).await;
    let Some(lock) = CacheLock::block(
        &format!("profile_select_lock:playlist:{}", pool.id),
        PROFILE_LOCK_TIMEOUT,
        PROFILE_LOCK_TIMEOUT,
    )
    .await
    else {
        tracing::warn!(
            playlist_id = pool.id,
            "Timed out waiting for profile selection lock (redirect mode)"
        );
        return Ok(None);
    };
    let counts = connection_counts(pool, &profiles, &base, client).await;
    let profile = select_profile(pool, &profiles, pool.bypass_provider_limits, client, &counts).await;
    if let Some(profile) = &profile {
        record_assignment(pool, &profiles, profile.id, client).await;
        if let Some(client) = client
            && pool.enable_provider_affinity
        {
            store_client_affinity(client, pool.id, profile.id).await;
        }
    }
    lock.release().await;
    Ok(profile)
}

#[cfg(test)]
mod m3u_credential_tests {
    use super::{M3uCredentials, PlaylistProfile};

    fn account(url: &str, username: &str, password: &str) -> Option<M3uCredentials> {
        Some(M3uCredentials {
            url: url.to_owned(),
            username: username.to_owned(),
            password: password.to_owned(),
        })
    }

    #[test]
    fn reads_the_account_in_an_m3u_url() {
        let parse = |url: &str| PlaylistProfile::parse_m3u_url_credentials(Some(url));
        assert_eq!(
            parse(" http://host.test:8080/get.php?username=a%40b&password=p&type=m3u_plus "),
            account("http://host.test:8080", "a@b", "p")
        );
        assert_eq!(
            parse("http://host.test/playlist/user/pass/m3u_plus"),
            account("http://host.test", "user", "pass")
        );
        assert_eq!(
            parse("https://host.test/user/pass/playlist.m3u8"),
            account("https://host.test", "user", "pass")
        );
        assert_eq!(
            parse("http://host.test/user/pass/M3U_PLUS"),
            account("http://host.test", "user", "pass")
        );
        assert_eq!(parse("http://host.test/live/pass/m3u"), None);
        assert_eq!(parse("http://host.test/get.php?username=a&password="), None);
        assert_eq!(parse("ftp://host.test/user/pass/m3u"), None);
        assert_eq!(PlaylistProfile::parse_m3u_url_credentials(None), None);
    }

    #[test]
    fn reduces_a_provider_url_to_its_base() {
        assert_eq!(
            PlaylistProfile::provider_base_url("http://host.test/get.php?x=1"),
            "http://host.test"
        );
        assert_eq!(
            PlaylistProfile::provider_base_url("http://host.test/sub/list.m3u8"),
            "http://host.test/sub"
        );
        assert_eq!(
            PlaylistProfile::provider_base_url("http://host.test:80/sub/"),
            "http://host.test:80/sub"
        );
    }

    #[test]
    fn fills_blank_credentials_from_a_pasted_url() {
        let normalize = PlaylistProfile::normalize_m3u_input;
        assert_eq!(
            normalize(
                Some("http://host.test/get.php?username=u&password=p".into()),
                None,
                Some("mine".into()),
                None
            ),
            (Some("http://host.test".into()), Some("u".into()), Some("mine".into()))
        );
        assert_eq!(
            normalize(Some("http://host.test/list.m3u".into()), Some("u".into()), None, None),
            (Some("http://host.test".into()), Some("u".into()), None)
        );
        assert_eq!(
            normalize(Some("  ".into()), None, None, None),
            (Some("  ".into()), None, None)
        );
    }
}
