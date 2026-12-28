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
use laravel::model::update;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::media::tmdb::enrichment;
use crate::models::Channel;
use crate::playlist::import::provider::{Provider, Throttle};
use crate::playlist::import::xtream::set_progress;
use crate::support::{app_time, json, numbers, strings, url};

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
    /// Whether it may be on a private address (`network_guard::sources_reach_private()`).
    #[serde(default)]
    pub reach_private: bool,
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
    /// Named channels (the fetch actions, `ProcessVodChannels` with a channel): the playlist's
    /// progress is left alone and the outcome lists the channels that succeeded.
    #[serde(default)]
    pub items: bool,
    /// Overwrite existing metadata (`fetchMetadata(refresh: true)`): channels fetched before are
    /// fetched again instead of counting as done.
    #[serde(default)]
    pub refresh: bool,
    /// `fetchMetadata(preferTmdb: true)`: an enriched title keeps its TMDB-owned info keys.
    #[serde(default)]
    pub prefer_tmdb: bool,
}

fn default_concurrency() -> usize {
    12
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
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
    /// Named channels only: the ids `fetchMetadata()` returned true for, in id order (the
    /// editor looks their TMDB ids up, as it does after a single channel's fetch).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub succeeded_ids: Option<Vec<i64>>,
}

/// `XtreamRateLimitedException`
pub(crate) struct RateLimited;

/// The run's shared provider state: the current server and fallbacks, which rotate when a
/// fallback answers (`call()`), and the rate-limit flag that cancels the batch.
pub(crate) struct Session {
    xtream: Mutex<Xtream>,
    provider: Provider,
    pub(crate) rate_limited: AtomicBool,
    /// The batch was cancelled: chunks that haven't started return straight away.
    cancelled: AtomicBool,
    /// Why the network guard refused a URL, which says more than that every URL failed.
    refusal: Mutex<Option<String>>,
    pub(crate) promoted: Mutex<Option<String>>,
    pub(crate) cooldown_started: AtomicBool,
}

impl Session {
    pub(crate) fn new(xtream: Xtream, throttle: Throttle, rate_limited: bool) -> Self {
        Self {
            xtream: Mutex::new(xtream),
            provider: Provider {
                user_agent: String::new(),
                verify_tls: true,
                throttle,
                reach_private: false,
            },
            rate_limited: AtomicBool::new(rate_limited),
            cancelled: AtomicBool::new(false),
            refusal: Mutex::new(None),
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
            url::urlencode(&xtream.username),
            url::urlencode(&xtream.password),
            url::urlencode(id)
        )
    }

    /// `makeUrl($action)`: an action without a parameter (a category listing).
    pub(crate) fn listing_url(&self, action: &str) -> String {
        let url = self.action_url(action, "", "");
        url.strip_suffix("&=").unwrap_or(&url).to_owned()
    }

    fn vod_info_url(&self, vod_id: &str) -> String {
        self.action_url("get_vod_info", "vod_id", vod_id)
    }

    /// `buildSeriesUrl($id, $ext)`: the current server, credentials as they are.
    pub(crate) fn series_url(&self, id: &str, extension: &str) -> String {
        let xtream = self.xtream.lock().unwrap();
        let extension = if strings::falsy(extension) {
            String::new()
        } else {
            format!(".{extension}")
        };
        format!(
            "{}/series/{}/{}/{id}{extension}",
            xtream.server, xtream.username, xtream.password
        )
    }

    // Each fallback can point to another provider. Release the previous slot
    // before trying it and keep the retries for one address under one slot.
    async fn request(&self, url: &str, timeout: i64) -> Result<Option<Value>, RateLimited> {
        self.provider
            .throttled_task(Some(url), || self.attempt(url, timeout))
            .await
    }

    /// `attemptCall()`: up to `retry_limit` tries a second apart; a 429 starts the cooldown.
    async fn attempt(&self, url: &str, timeout: i64) -> Result<Option<Value>, RateLimited> {
        // Another chunk can start a cooldown while this request waits for a slot.
        if self.rate_limited.load(Ordering::SeqCst) {
            return Err(RateLimited);
        }
        // A job queued before the setting was turned on follows it too
        let queued_private = self.xtream.lock().unwrap().reach_private;
        let reach_private = queued_private || crate::support::network_guard::private_sources_allowed().await;
        let (provider, retry_limit) = {
            let xtream = self.xtream.lock().unwrap();
            let provider = Provider {
                user_agent: xtream.user_agent.clone(),
                verify_tls: xtream.verify_tls,
                throttle: Throttle::default(),
                reach_private,
            };
            (provider, xtream.retry_limit)
        };
        let mut attempts = 0;
        loop {
            match provider.fetch(url, timeout).await {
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
                Err(failed) if failed.status == Some(429) => {
                    self.cooldown_started.store(true, Ordering::SeqCst);
                    return Err(RateLimited);
                }
                Err(failed) if failed.refused => {
                    tracing::warn!("Xtream URL refused: {}", failed.message);
                    *self.refusal.lock().unwrap() = Some(failed.message);
                    return Ok(None);
                }
                _ => {}
            }
            attempts += 1;
            if attempts >= retry_limit {
                return Ok(None);
            }
            laravel::task::sleep(Duration::from_secs(1)).await;
        }
    }

    /// `call()`: the primary, then each fallback, rotating the first that answers to primary.
    pub(crate) async fn call(&self, url: &str, timeout: i64) -> Result<Result<Value, String>, RateLimited> {
        if let Some(result) = self.request(url, timeout).await? {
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
            if let Some(result) = self.request(&fallback_url, timeout).await? {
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
        if let Some(refusal) = self.refusal.lock().unwrap().take() {
            return Ok(Err(refusal));
        }
        Ok(Err(format!(
            "All Xtream API URLs failed (primary + {} fallbacks)",
            fallbacks.len()
        )))
    }
}

pub async fn fetch(options: &Options, timezone: &TimeZone) -> laravel::Result<Outcome> {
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
    let succeeded_ids = Mutex::new(Vec::new());

    let total_chunks = options.chunks.len();
    let limit = options.batch_concurrency.max(1);
    let chunk_runs = options.chunks.iter().cloned().enumerate().map(|(index, ids)| {
        let session = &session;
        let attempted = &attempted;
        let failed = &failed;
        let failed_chunks = &failed_chunks;
        let release_dates = &release_dates;
        let succeeded_ids = &succeeded_ids;
        async move {
            // A cancelled batch's remaining chunks return straight away
            if session.cancelled.load(Ordering::SeqCst) {
                return Ok::<_, laravel::Error>(());
            }
            // `$playlist->channels()->whereIn('id', $ids)->orderBy('id')->get()`
            let rows = Channel::query()
                .filter(
                    Channel::playlist_id.eq(options.playlist_id)
                        & Channel::playlist_id.is_not_null()
                        & Channel::id.is_in(ids.iter().copied())
                        & Channel::is_aio_failover_clone.eq(false),
                )
                .order_by(Channel::id.asc())
                .get()
                .await?;
            let count = ids.len();
            for (position, row) in rows.iter().enumerate() {
                let result = fetch_channel(session, row, options.refresh, options.prefer_tmdb, timezone).await;
                match result {
                    Err(RateLimited) => {
                        tracing::warn!(
                            playlist_id = options.playlist_id,
                            chunk = index,
                            "aborting VOD metadata: Xtream account is rate limited"
                        );
                        session.rate_limited.store(true, Ordering::SeqCst);
                        session.cancelled.store(true, Ordering::SeqCst);
                        failed_chunks.fetch_add(1, Ordering::SeqCst);
                        return Ok(());
                    }
                    Ok((fetched, release_date)) => {
                        attempted.fetch_add(1, Ordering::SeqCst);
                        if !fetched {
                            failed.fetch_add(1, Ordering::SeqCst);
                        } else if options.items {
                            succeeded_ids.lock().unwrap().push(row.id);
                        }
                        if let Some(date) = release_date {
                            release_dates.lock().unwrap().insert(row.id.to_string(), date);
                        }
                    }
                }
                if position % 10 == 0 && !options.items {
                    let progress = (index as f64 + position as f64 / count.max(1) as f64) / total_chunks as f64 * 100.0;
                    let _ = set_progress(options.playlist_id, "vod_progress", progress.min(99.0), timezone).await;
                }
            }
            if options.items {
                return Ok(());
            }
            let progress = (index as f64 + 1.0) / total_chunks as f64 * 100.0;
            let _ = set_progress(options.playlist_id, "vod_progress", progress.min(99.0), timezone).await;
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
    if options.items {
        let mut ids = succeeded_ids.into_inner().unwrap();
        ids.sort_unstable();
        outcome.succeeded_ids = Some(ids);
    }
    Ok(outcome)
}

/// `Channel::fetchMetadata($xtream, $refresh, skipTmdb: true)`: whether it fetched, and the
/// release date when the channel has no year yet.
async fn fetch_channel(
    session: &Session,
    channel: &Channel,
    refresh: bool,
    prefer_tmdb: bool,
    timezone: &TimeZone,
) -> Result<(bool, Option<String>), RateLimited> {
    if !channel.is_vod.unwrap_or(false) {
        return Ok((false, None));
    }
    if channel.is_custom.unwrap_or(false) || (!refresh && channel.last_metadata_fetch.is_some()) {
        return Ok((true, None));
    }
    let id = channel.id;
    let source_id = channel.source_id.clone().unwrap_or_default();

    let url = session.vod_info_url(&source_id);
    let movie_data = match session.call(&url, 60).await? {
        Ok(movie_data) => movie_data,
        Err(message) => {
            tracing::error!(channel_id = id, "Failed to fetch metadata for VOD: {message}");
            return Ok((false, None));
        }
    };
    let movie_data = json::decoded_as_array(movie_data);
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
        Some(Value::String(string)) => strings::falsy(string),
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
    let year = channel.year.as_deref().map(numbers::int).unwrap_or(0);
    let date_to_parse = if year == 0 && (truthy(&release_date) || truthy(&release_date_alt)) {
        release_date
            .clone()
            .or(release_date_alt.clone())
            .map(|date| json::to_string(&date))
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
    let existing = decode_object(channel.info.clone());
    let preferred: &[&str] = if prefer_tmdb {
        &enrichment::PREFERRED_VOD_INFO_KEYS
    } else {
        &[]
    };
    let info = enrichment::preserve_on_provider_refresh(&existing, incoming, preferred);
    let movie_data_update = movie_data.get("movie_data").cloned().unwrap_or(Value::Null);

    let now = app_time::now(timezone);
    let written = update!(Channel::query().filter(Channel::id.eq(id)) {
        info: info.map(Value::Object),
        movie_data: (!movie_data_update.is_null()).then_some(movie_data_update),
        last_metadata_fetch: Some(now),
        updated_at: Some(now),
    })
    .await;
    if let Err(error) = written {
        tracing::error!(channel_id = id, %error, "Failed to fetch metadata for VOD");
        return Ok((false, None));
    }
    Ok((true, date_to_parse))
}

fn decode_object(value: Option<Value>) -> Map<String, Value> {
    match value.map(json::decoded_as_array) {
        Some(Value::Object(map)) => map,
        Some(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item))
            .collect(),
        _ => Map::new(),
    }
}
