//! `ProcessVodChannelsChunk`: fetch each VOD channel's `get_vod_info` from the Xtream provider
//! and store its `info` and `movie_data` (`Channel::fetchMetadata($xtream, skipTmdb: true)`).
//!
//! The editor's `ProcessVodChannels` picks the channels and sends the provider's URLs and
//! credentials; it parses release-date years (PHP's `DateTime` accepts too many formats to
//! port), records a rate-limit cooldown or promoted fallback URL, and runs
//! `ProcessVodChannelsComplete` afterwards.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use laravel::db::sqlx::{self, PgPool, Row};
use laravel::http::client;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::php;
use crate::playlist_import::provider::{Provider, Throttle};
use crate::playlist_import::xtream::{set_progress, wall_clock};

/// The provider, as `XtreamService::init($playlist, retryLimit: 5)` resolves it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Xtream {
    pub server: String,
    pub username: String,
    pub password: String,
    /// `getOrderedXtreamUrls()` without the primary.
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub user_agent: String,
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    #[serde(default = "default_retry_limit")]
    pub retry_limit: u32,
}

fn default_true() -> bool {
    true
}

fn default_retry_limit() -> u32 {
    5
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    /// The chunks `ProcessVodChannels` built, 100 ids each, in order.
    pub chunks: Vec<Vec<i64>>,
    /// None when the playlist isn't an Xtream playlist (every chunk returns early).
    #[serde(default)]
    pub xtream: Option<Xtream>,
    /// The account was already in a rate-limit cooldown at hand-off.
    #[serde(default)]
    pub rate_limited: bool,
    #[serde(default)]
    pub throttle: Throttle,
    #[serde(default = "default_concurrency")]
    pub batch_concurrency: usize,
}

fn default_concurrency() -> usize {
    12
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub attempted: u64,
    pub failed: u64,
    pub total_chunks: usize,
    /// Chunks the batch would count as failed (the one that hit the rate limit).
    pub failed_chunks: u64,
    /// A 429 started the account's cooldown; the editor records it.
    pub cooldown_started: bool,
    /// A fallback URL answered; the editor promotes it to the primary.
    pub promoted_url: Option<String>,
    /// Channel id => release date, for channels without a year (PHP parses it).
    pub release_dates: HashMap<String, String>,
}

/// `XtreamRateLimitedException`
pub(crate) struct RateLimited;

/// The run's shared provider state: the current server and fallbacks, which rotate when a
/// fallback answers (`call()`), and the rate-limit flag that cancels the batch.
pub(crate) struct Session {
    xtream: Mutex<Xtream>,
    pub(crate) provider: Provider,
    pub(crate) rate_limited: AtomicBool,
    /// The batch was cancelled: chunks that haven't started return straight away.
    cancelled: AtomicBool,
    pub(crate) promoted: Mutex<Option<String>>,
    pub(crate) cooldown_started: AtomicBool,
}

/// `urlencode()`: RFC 1738, so spaces become `+`.
fn urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => encoded.push(byte as char),
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

impl Session {
    pub(crate) fn new(xtream: Xtream, throttle: Throttle, rate_limited: bool) -> Self {
        Self {
            xtream: Mutex::new(xtream),
            provider: Provider {
                user_agent: String::new(),
                verify_tls: true,
                throttle,
            },
            rate_limited: AtomicBool::new(rate_limited),
            cancelled: AtomicBool::new(false),
            promoted: Mutex::new(None),
            cooldown_started: AtomicBool::new(false),
        }
    }

    /// `makeUrl($action, [$key => $id])`, prefixing the server with `http://` when it has no
    /// scheme, as makeUrl() does to the service's server.
    pub(crate) fn action_url(&self, action: &str, key: &str, id: &str) -> String {
        let mut xtream = self.xtream.lock().unwrap();
        if !xtream.server.starts_with("http://") && !xtream.server.starts_with("https://") {
            xtream.server = format!("http://{}", xtream.server);
        }
        format!(
            "{}/player_api.php?username={}&password={}&action={action}&{key}={}",
            xtream.server,
            urlencode(&xtream.username),
            urlencode(&xtream.password),
            urlencode(id)
        )
    }

    fn vod_info_url(&self, vod_id: &str) -> String {
        self.action_url("get_vod_info", "vod_id", vod_id)
    }

    /// `buildSeriesUrl($id, $ext)`: the current server, credentials as they are.
    pub(crate) fn series_url(&self, id: &str, extension: &str) -> String {
        let xtream = self.xtream.lock().unwrap();
        let extension = if php::falsy(extension) {
            String::new()
        } else {
            format!(".{extension}")
        };
        format!(
            "{}/series/{}/{}/{id}{extension}",
            xtream.server, xtream.username, xtream.password
        )
    }

    /// `attemptCall()`: up to `retry_limit` tries a second apart; a 429 starts the cooldown.
    async fn attempt(&self, url: &str, timeout: i64) -> Result<Option<Value>, RateLimited> {
        let (user_agent, verify, retry_limit) = {
            let xtream = self.xtream.lock().unwrap();
            (xtream.user_agent.clone(), xtream.verify_tls, xtream.retry_limit)
        };
        let mut attempts = 0;
        loop {
            let response = client::get(url)
                .user_agent(&user_agent)
                .timeout(timeout.seconds())
                .configure_transport(move |transport| transport.tls_danger_accept_invalid_certs(!verify))
                .send()
                .await;
            match response {
                Ok(response) if response.status().as_u16() == 200 => {
                    // `$response->json()`: null when the body isn't JSON, which ends the attempts
                    return Ok(serde_json::from_slice::<Value>(response.bytes())
                        .ok()
                        .filter(|value| !value.is_null()));
                }
                Ok(response) if response.status().as_u16() == 429 => {
                    self.cooldown_started.store(true, Ordering::SeqCst);
                    return Err(RateLimited);
                }
                Err(client::Error::Status(response)) if response.status().as_u16() == 429 => {
                    self.cooldown_started.store(true, Ordering::SeqCst);
                    return Err(RateLimited);
                }
                _ => {}
            }
            attempts += 1;
            if attempts >= retry_limit {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// `call()`: the primary, then each fallback, rotating the first that answers to primary.
    pub(crate) async fn call(&self, url: &str, timeout: i64) -> Result<Result<Value, String>, RateLimited> {
        if self.rate_limited.load(Ordering::SeqCst) {
            return Err(RateLimited);
        }
        if let Some(result) = self.attempt(url, timeout).await? {
            return Ok(Ok(result));
        }
        let (original, fallbacks) = {
            let xtream = self.xtream.lock().unwrap();
            (xtream.server.clone(), xtream.fallback_urls.clone())
        };
        for fallback in &fallbacks {
            let fallback = fallback.trim_end_matches('/').to_string();
            let fallback_url = url.replace(original.trim_end_matches('/'), &fallback.replace(' ', "%20"));
            tracing::info!("Xtream failover: trying a fallback URL");
            if let Some(result) = self.attempt(&fallback_url, timeout).await? {
                let mut xtream = self.xtream.lock().unwrap();
                xtream.server = fallback.clone();
                xtream.fallback_urls.retain(|url| url.trim_end_matches('/') != fallback);
                if !original.is_empty() {
                    xtream.fallback_urls.push(original.clone());
                }
                *self.promoted.lock().unwrap() = Some(fallback);
                return Ok(Ok(result));
            }
        }
        Ok(Err(format!(
            "All Xtream API URLs failed (primary + {} fallbacks)",
            fallbacks.len()
        )))
    }
}

pub async fn fetch(pool: &PgPool, options: &Options, timezone: &TimeZone) -> Result<Outcome, sqlx::Error> {
    let mut outcome = Outcome {
        total_chunks: options.chunks.len(),
        ..Outcome::default()
    };
    let Some(xtream) = options.xtream.clone() else {
        tracing::error!(
            playlist_id = options.playlist_id,
            "Xtream service initialization failed for VOD metadata"
        );
        return Ok(outcome);
    };
    let session = Session::new(xtream, options.throttle.clone(), options.rate_limited);
    let attempted = AtomicU64::new(0);
    let failed = AtomicU64::new(0);
    let failed_chunks = AtomicU64::new(0);
    let release_dates = Mutex::new(HashMap::new());

    let total_chunks = options.chunks.len();
    let limit = options.batch_concurrency.max(1);
    let chunk_runs = options.chunks.iter().cloned().enumerate().map(|(index, ids)| {
        let session = &session;
        let attempted = &attempted;
        let failed = &failed;
        let failed_chunks = &failed_chunks;
        let release_dates = &release_dates;
        async move {
            // A cancelled batch's remaining chunks return straight away
            if session.cancelled.load(Ordering::SeqCst) {
                return Ok::<_, sqlx::Error>(());
            }
            let rows = sqlx::query(
                "select \"id\", \"is_vod\", \"is_custom\", \"last_metadata_fetch\" is not null as \"fetched\", \"source_id\"::text as \"source_id\", \
                 \"year\", \"info\"::text as \"info\", \"movie_data\"::text as \"movie_data\" from \"channels\" \
                 where \"channels\".\"playlist_id\" = $1 and \"channels\".\"playlist_id\" is not null and \"id\" = any($2) \
                 and \"is_aio_failover_clone\" = false order by \"id\" asc",
            )
            .bind(options.playlist_id)
            .bind(&ids)
            .fetch_all(pool)
            .await?;
            let count = ids.len();
            for (position, row) in rows.iter().enumerate() {
                let result = session
                    .provider
                    .throttled_task(|| fetch_channel(pool, session, row, timezone))
                    .await;
                match result {
                    Err(RateLimited) => {
                        tracing::warn!(playlist_id = options.playlist_id, chunk = index, "aborting VOD metadata: Xtream account is rate limited");
                        session.rate_limited.store(true, Ordering::SeqCst);
                        session.cancelled.store(true, Ordering::SeqCst);
                        failed_chunks.fetch_add(1, Ordering::SeqCst);
                        return Ok(());
                    }
                    Ok((fetched, release_date)) => {
                        attempted.fetch_add(1, Ordering::SeqCst);
                        if !fetched {
                            failed.fetch_add(1, Ordering::SeqCst);
                        }
                        if let Some(date) = release_date {
                            release_dates.lock().unwrap().insert(row.get::<i64, _>("id").to_string(), date);
                        }
                    }
                }
                if position % 10 == 0 {
                    let progress = (index as f64 + position as f64 / count.max(1) as f64) / total_chunks as f64 * 100.0;
                    let _ = set_progress(pool, options.playlist_id, "vod_progress", progress.min(99.0), timezone).await;
                }
            }
            let progress = (index as f64 + 1.0) / total_chunks as f64 * 100.0;
            let _ = set_progress(pool, options.playlist_id, "vod_progress", progress.min(99.0), timezone).await;
            Ok(())
        }
    });
    let mut runs = stream::iter(chunk_runs).buffer_unordered(limit);
    while let Some(result) = runs.next().await {
        result?;
    }
    drop(runs);

    outcome.attempted = attempted.load(Ordering::SeqCst);
    outcome.failed = failed.load(Ordering::SeqCst);
    outcome.failed_chunks = failed_chunks.load(Ordering::SeqCst);
    outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
    outcome.promoted_url = session.promoted.lock().unwrap().clone();
    outcome.release_dates = release_dates.into_inner().unwrap();
    Ok(outcome)
}

/// `Channel::fetchMetadata($xtream, skipTmdb: true)`: whether it fetched, and the release date
/// when the channel has no year yet.
async fn fetch_channel(
    pool: &PgPool,
    session: &Session,
    row: &sqlx::postgres::PgRow,
    timezone: &TimeZone,
) -> Result<(bool, Option<String>), RateLimited> {
    if !row.get::<Option<bool>, _>("is_vod").unwrap_or(false) {
        return Ok((false, None));
    }
    if row.get::<Option<bool>, _>("is_custom").unwrap_or(false) || row.get::<bool, _>("fetched") {
        return Ok((true, None));
    }
    let id: i64 = row.get("id");
    let source_id: String = row.get::<Option<String>, _>("source_id").unwrap_or_default();

    let url = session.vod_info_url(&source_id);
    let movie_data = match session.call(&url, 60).await? {
        Ok(movie_data) => movie_data,
        Err(message) => {
            tracing::error!(channel_id = id, "Failed to fetch metadata for VOD: {message}");
            return Ok((false, None));
        }
    };
    let movie_data = php::decoded_as_array(movie_data);
    let Value::Object(mut movie_data) = movie_data else {
        // An empty list has no info; any other JSON can't be the array getVodInfo() returns
        if !matches!(movie_data, Value::Array(_)) {
            tracing::error!(channel_id = id, "Failed to fetch metadata for VOD: unexpected response");
        }
        return Ok((false, None));
    };

    let empty = |value: Option<&Value>| match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(bool)) => !bool,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::String(string)) => php::falsy(string),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
    };
    if empty(movie_data.get("info")) && empty(movie_data.get("movie_data")) {
        tracing::warn!(
            channel_id = id,
            source_id,
            "VOD metadata fetch returned no data for channel"
        );
        return Ok((false, None));
    }

    let info_key = |name: &str| {
        movie_data
            .get("info")
            .and_then(|info| info.get(name))
            .filter(|value| !value.is_null())
            .cloned()
    };
    let release_date = info_key("release_date");
    let release_date_alt = info_key("releasedate");
    let truthy = |value: &Option<Value>| !empty(value.as_ref());
    if !truthy(&release_date)
        && truthy(&release_date_alt)
        && let Some(Value::Object(info)) = movie_data.get_mut("info")
    {
        info.insert("release_date".into(), release_date_alt.clone().unwrap());
    }
    let year = row
        .get::<Option<String>, _>("year")
        .map(|year| php::int(&year))
        .unwrap_or(0);
    let date_to_parse = if year == 0 && (truthy(&release_date) || truthy(&release_date_alt)) {
        release_date
            .clone()
            .or(release_date_alt.clone())
            .map(|date| php::to_string(&date))
    } else {
        None
    };

    let incoming = match movie_data.get("info") {
        None | Some(Value::Null) => None,
        Some(Value::Object(info)) => Some(info.clone()),
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (index.to_string(), item.clone()))
                .collect(),
        ),
        Some(_) => {
            // preserveOnProviderRefresh(?array) with a scalar throws, failing the chunk
            tracing::error!(
                channel_id = id,
                "Failed to fetch metadata for VOD: info is not an array"
            );
            return Ok((false, None));
        }
    };
    let existing = decode_object(row.get("info"));
    let info = preserve_on_provider_refresh(existing, incoming);
    let movie_data_update = movie_data.get("movie_data").cloned().unwrap_or(Value::Null);

    let info_json = info.map(|info| php::json_encode_ascii(&Value::Object(info)));
    let movie_data_json = (!movie_data_update.is_null()).then(|| php::json_encode_ascii(&movie_data_update));
    let now = wall_clock(Timestamp::now(), timezone);
    let written = sqlx::query(
        "update \"channels\" set \"info\" = $1::jsonb, \"movie_data\" = $2::jsonb, \"last_metadata_fetch\" = $3::timestamp, \
         \"updated_at\" = $3::timestamp where \"id\" = $4",
    )
    .bind(info_json)
    .bind(movie_data_json)
    .bind(&now)
    .bind(id)
    .execute(pool)
    .await;
    if let Err(error) = written {
        tracing::error!(channel_id = id, %error, "Failed to fetch metadata for VOD");
        return Ok((false, None));
    }
    Ok((true, date_to_parse))
}

fn decode_object(text: Option<String>) -> Map<String, Value> {
    match text
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(php::decoded_as_array)
    {
        Some(Value::Object(map)) => map,
        Some(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item))
            .collect(),
        _ => Map::new(),
    }
}

/// Laravel's `blank()`.
pub(crate) fn blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(string)) => string.trim().is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

const PROVIDER_ABSENT_KEYS: [&str; 7] = [
    "cast_list",
    "clearlogo",
    "related_tmdb",
    "content_rating",
    "networks",
    "tmdb_certification",
    "studios",
];
const TMDB_MARKER_KEYS: [&str; 2] = ["tmdb_genre_checked", "tmdb_episodes_checked_at"];
const TMDB_FILLED_KEYS: [&str; 3] = ["plot", "cover", "cover_big"];

/// `TmdbEnrichment::preserveOnProviderRefresh($existing, $incoming)` (no preferred keys).
pub(crate) fn preserve_on_provider_refresh(
    existing: Map<String, Value>,
    incoming: Option<Map<String, Value>>,
) -> Option<Map<String, Value>> {
    let mut incoming = incoming?;
    if existing.is_empty() {
        return Some(incoming);
    }
    for key in PROVIDER_ABSENT_KEYS.iter().chain(TMDB_MARKER_KEYS.iter()) {
        if let Some(value) = existing.get(*key)
            && !incoming.contains_key(*key)
        {
            incoming.insert((*key).into(), value.clone());
        }
    }
    if existing.contains_key("related_tmdb") {
        for key in TMDB_FILLED_KEYS {
            if blank(incoming.get(key)) && !blank(existing.get(key)) {
                incoming.insert(key.into(), existing[key].clone());
            }
        }
    }
    Some(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urlencodes_like_php() {
        assert_eq!(urlencode("a b&c/é~"), "a+b%26c%2F%C3%A9%7E");
    }

    #[test]
    fn keeps_tmdb_enrichment_across_provider_refreshes() {
        let existing = json!({"plot": "TMDB plot", "related_tmdb": [1], "clearlogo": "x.png", "cover": ""});
        let incoming = json!({"plot": " ", "name": "Movie"});
        let merged = preserve_on_provider_refresh(
            existing.as_object().unwrap().clone(),
            Some(incoming.as_object().unwrap().clone()),
        )
        .unwrap();
        assert_eq!(
            Value::Object(merged),
            json!({"plot": "TMDB plot", "name": "Movie", "clearlogo": "x.png", "related_tmdb": [1]})
        );
    }
}
