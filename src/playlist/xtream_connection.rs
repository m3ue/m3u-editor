//! A playlist's provider connection (`XtreamService::init($playlist, retryLimit: 5)`), its
//! rate-limit cooldown, and the provider throttle settings.

use laravel::db::{self, col};
use serde_json::Value;

use crate::media::vod_metadata::Xtream;
use crate::playlist::import::provider::Throttle;
use crate::support::json;
use crate::support::network_guard;
use crate::support::settings::GeneralSettings;

/// `XtreamService::DEFAULT_USER_AGENT`.
pub const DEFAULT_USER_AGENT: &str = "VLC/3.0.21 LibVLC/3.0.21";
/// `XtreamService::RATE_LIMIT_COOLDOWN_SECONDS`.
const RATE_LIMIT_COOLDOWN_SECONDS: i64 = 900;

#[derive(db::FromRow)]
struct Row {
    user_id: i64,
    xtream: Option<bool>,
    xtream_config: Option<Value>,
    xtream_fallback_urls: Option<Value>,
    user_agent: Option<String>,
    disable_ssl_verification: Option<bool>,
}

/// The playlist's provider, or `None` when it isn't an Xtream playlist.
pub async fn connection(playlist_id: i64) -> laravel::Result<Option<Xtream>> {
    connection_with(playlist_id, None).await
}

/// An account's `url`, `username` and `password`, as `XtreamService::init()` reads them from
/// an `xtream_config`.
#[derive(Debug, Clone)]
pub struct Account {
    pub server: String,
    pub username: String,
    pub password: String,
}

/// `XtreamService::make(playlist: $playlist, xtream_config: $config)`: the playlist's request
/// settings and fallback URLs (without the account's own), with `account` in place of the
/// playlist's (`None`: the playlist's own). `None` when it isn't an Xtream playlist.
pub async fn connection_with(playlist_id: i64, account: Option<Account>) -> laravel::Result<Option<Xtream>> {
    let row: Option<Row> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select([
            "user_id",
            "xtream",
            "xtream_config",
            "xtream_fallback_urls",
            "user_agent",
            "disable_ssl_verification",
        ])
        .first()
        .await?;
    let Some(row) = row.filter(|row| row.xtream.unwrap_or(false)) else {
        return Ok(None);
    };
    let config = row.xtream_config.unwrap_or(Value::Null);
    let field = |key: &str| {
        config
            .get(key)
            .filter(|value| !value.is_null())
            .map(json::to_string)
            .unwrap_or_default()
    };
    let account = account.unwrap_or_else(|| Account {
        server: field("url"),
        username: field("username"),
        password: field("password"),
    });
    let server = account.server;
    let primary = server.trim_end_matches('/').to_owned();

    // `getOrderedXtreamUrls()` without the primary
    let mut urls: Vec<String> = Vec::new();
    if json::truthy(config.get("url").unwrap_or(&Value::Null)) {
        urls.push(field("url").trim_end_matches('/').to_owned());
    }
    for url in crate::playlist::output::items(row.xtream_fallback_urls.as_ref()) {
        let normalized = json::to_string(&url).trim_end_matches('/').to_owned();
        if !normalized.is_empty() && !urls.contains(&normalized) {
            urls.push(normalized);
        }
    }
    let fallback_urls = urls
        .into_iter()
        .filter(|url| url.trim_end_matches('/') != primary)
        .collect();

    Ok(Some(Xtream {
        server,
        username: account.username,
        password: account.password,
        fallback_urls,
        user_agent: row
            .user_agent
            .filter(|agent| crate::playlist::output::m3u::php_truthy(agent))
            .unwrap_or_else(|| DEFAULT_USER_AGENT.into()),
        verify_tls: !row.disable_ssl_verification.unwrap_or(false),
        retry_limit: 5,
        reach_private: network_guard::sources_reach_private(row.user_id).await?,
    }))
}

/// `rateLimitCacheKey()`.
fn rate_limit_key(xtream: &Xtream) -> String {
    use sha2::{Digest, Sha256};
    let account = format!("{}|{}", xtream.username.trim().to_lowercase(), xtream.password);
    format!("xtream-rate-limit:{}", hex::encode(Sha256::digest(account.as_bytes())))
}

/// `isRateLimited()`: the account's cooldown hasn't passed.
pub async fn is_rate_limited(xtream: &Xtream) -> bool {
    let now = crate::support::app_time::instant();
    crate::support::php_cache::get_instant(&rate_limit_key(xtream))
        .await
        .is_some_and(|retry_at| retry_at > now)
}

/// `startRateLimitCooldown()`: the account's fifteen-minute cooldown after a 429.
pub async fn start_rate_limit_cooldown(xtream: &Xtream) {
    let now = crate::support::app_time::instant();
    let retry_at = laravel::time::Timestamp::from_second(now.as_second() + RATE_LIMIT_COOLDOWN_SECONDS).unwrap_or(now);
    crate::support::php_cache::put_instant(&rate_limit_key(xtream), retry_at, now).await;
}

/// `RustWorker::providerThrottle()`.
pub fn provider_throttle(settings: &GeneralSettings) -> Throttle {
    Throttle {
        enabled: settings.bool("enable_provider_request_delay", false),
        delay_ms: settings.value("provider_request_delay_ms").map_or(0, json::int).max(0) as u64,
        max_concurrent: settings.value("provider_max_concurrent_requests").map_or(2, json::int),
    }
}

/// `Playlist::promoteXtreamUrl()`: a fallback URL that answered becomes the primary, and the
/// playlist's provider EPGs and the aliases inheriting its DNS failover follow it. The save
/// fires the playlist's `updated` listeners, as Eloquent's does.
pub async fn promote_url(
    playlist_id: i64,
    working_url: &str,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<()> {
    #[derive(db::FromRow)]
    struct Playlist {
        user_id: i64,
        xtream_config: Option<Value>,
        xtream_fallback_urls: Option<Value>,
    }
    let Some(playlist): Option<Playlist> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select(["user_id", "xtream_config", "xtream_fallback_urls"])
        .first()
        .await?
    else {
        return Ok(());
    };
    let config = playlist.xtream_config.clone().unwrap_or(Value::Null);
    let mut all_urls: Vec<String> = Vec::new();
    if let Some(primary) = config.get("url").filter(|url| json::truthy(url)) {
        all_urls.push(json::to_string(primary).trim_end_matches('/').to_owned());
    }
    for url in crate::playlist::output::items(playlist.xtream_fallback_urls.as_ref()) {
        let normalized = json::to_string(&url).trim_end_matches('/').to_owned();
        if !normalized.is_empty() && !all_urls.contains(&normalized) {
            all_urls.push(normalized);
        }
    }
    let working_url = working_url.trim_end_matches('/').replace(' ', "%20");
    if !all_urls.contains(&working_url) {
        return Ok(());
    }
    let old_primary = config
        .get("url")
        .filter(|url| !url.is_null())
        .map(json::to_string)
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    let new_fallbacks: Vec<String> = all_urls.into_iter().filter(|url| *url != working_url).collect();

    let encode = |key: &str| {
        crate::support::url::urlencode(
            &config
                .get(key)
                .filter(|value| !value.is_null())
                .map(json::to_string)
                .unwrap_or_default(),
        )
    };
    let (username, password) = (encode("username"), encode("password"));
    let epg_url = format!("{working_url}/xmltv.php?username={username}&password={password}");

    // The playlist's own provider EPGs (remote URL sources only)
    db::table("epgs")
        .filter(
            col("playlist_id").eq(playlist_id)
                & col("source_type").eq("url")
                & col("is_merged").eq(false)
                & col("url").is_not_null()
                & col("url").like("http%"),
        )
        .update(db::values! { url: epg_url.clone() })
        .await?;
    // Untied EPGs still on one of the now non-primary URLs
    if !new_fallbacks.is_empty() {
        let old_epg_urls: Vec<String> = new_fallbacks
            .iter()
            .map(|url| format!("{url}/xmltv.php?username={username}&password={password}"))
            .collect();
        db::table("epgs")
            .filter(col("user_id").eq(playlist.user_id) & col("playlist_id").is_null() & col("url").is_in(old_epg_urls))
            .update(db::values! { url: epg_url.clone() })
            .await?;
    }

    let now = crate::support::app_time::now(timezone);
    // Aliases inheriting the playlist's DNS failover
    if !old_primary.is_empty() && old_primary != working_url {
        #[derive(db::FromRow)]
        struct Alias {
            id: i64,
            xtream_config: Option<Value>,
        }
        let aliases: Vec<Alias> = db::table("playlist_aliases")
            .filter(col("playlist_id").eq(playlist_id) & col("inherit_dns_failover").eq(true))
            .order_by(col("id"))
            .select(["id", "xtream_config"])
            .get()
            .await?;
        for alias in aliases {
            let mut entries = match alias.xtream_config {
                Some(Value::String(text)) => serde_json::from_str(&text).unwrap_or(Value::Null),
                Some(value) => value,
                None => Value::Null,
            };
            let mut changed = false;
            if let Value::Array(items) = &mut entries {
                for entry in items.iter_mut() {
                    let url = entry
                        .get("url")
                        .filter(|url| !url.is_null())
                        .map(json::to_string)
                        .unwrap_or_default();
                    if new_fallbacks.contains(&url.trim_end_matches('/').to_owned())
                        && let Value::Object(map) = entry
                    {
                        map.insert("url".into(), Value::String(working_url.clone()));
                        changed = true;
                    }
                }
            }
            if changed {
                db::table("playlist_aliases")
                    .filter(col("id").eq(alias.id))
                    .update(db::values! {
                        xtream_config: entries,
                        updated_at: now,
                    })
                    .await?;
            }
        }
    }

    let mut config = config;
    if let Value::Object(map) = &mut config {
        map.insert("url".into(), Value::String(working_url));
    }
    // The `updating` hook's default sync schedule, then the `updated` listeners
    let interval: Option<String> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("sync_interval")
        .await?;
    let mut values = db::Values::new()
        .set("xtream_config", config)
        .set("xtream_fallback_urls", serde_json::json!(new_fallbacks))
        .set("updated_at", now);
    if interval.as_deref().is_none_or(crate::support::strings::falsy) {
        values = values.set("sync_interval", "0 0 * * *");
    }
    db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .update(values)
        .await?;
    crate::playlist::profiles::playlist_updated(playlist_id).await
}
