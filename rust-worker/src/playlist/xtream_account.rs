//! Provider account calls the editor makes outside an import, through `XtreamService`:
//!
//! - `UpdateXtreamStats`: a playlist's (or alias's) `userInfo()`.
//! - `RefreshPlaylistProfiles`: each profile's `userInfo()`, 3-5 seconds apart.
//! - `SyncXtreamSeries`: a category's series added from `get_series_info` (or flagged seen).
//! - `CheckXtreamDnsHealth`: every URL of a playlist's account timed (`XtreamHealthService`).
//!
//! The editor keeps what lives in PHP: the Laravel Cache entries (status cache, rate-limit
//! cooldowns), model events and the queued follow-ups, applied from each job's callback.

use std::sync::atomic::Ordering;
use std::time::Duration;

use laravel::db::{self, Values};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::media::vod_metadata::{Session, Xtream};
use crate::playlist::import::provider::Throttle;
use crate::playlist::import::xtream::wall_clock;
use crate::support::{json, numbers};

/// What one account call returned, with what the editor must record.
#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    /// The decoded response, or `None` when every URL failed (or the account is cooling down).
    pub info: Option<Value>,
    pub error: Option<String>,
    /// A 429 started the account's cooldown.
    pub cooldown_started: bool,
    /// A fallback URL answered; the editor promotes it on the playlist.
    pub promoted_url: Option<String>,
}

/// `userInfo($timeout)`: `{server}/player_api.php?username=..&password=..` as written (no
/// encoding, no scheme added), through `call()`'s retries and fallbacks.
pub async fn user_info(xtream: Xtream, timeout: i64, rate_limited: bool) -> Outcome {
    let url = format!(
        "{}/player_api.php?username={}&password={}",
        xtream.server, xtream.username, xtream.password
    );
    let session = Session::new(xtream, Throttle::default(), rate_limited);
    let mut outcome = Outcome::default();
    match session.call(&url, timeout).await {
        Ok(Ok(info)) => outcome.info = Some(info),
        Ok(Err(message)) => outcome.error = Some(message),
        Err(_) => outcome.error = Some("Xtream account is rate limited".into()),
    }
    outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
    outcome.promoted_url = session.promoted.lock().unwrap().clone();
    outcome
}

/// A profile to refresh, as `ProfileService::refreshProfile()` connects to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileCall {
    pub profile_id: i64,
    /// `null` when the service couldn't be built (the profile is reported as failed).
    #[serde(default)]
    pub xtream: Option<Xtream>,
    #[serde(default)]
    pub rate_limited: bool,
}

/// `RefreshPlaylistProfiles`: each profile's account in turn, waiting 3-5 seconds after each
/// when the job walks a playlist's profiles (`pause`).
pub async fn refresh_profiles(profiles: Vec<ProfileCall>, pause: bool) -> Vec<Value> {
    let mut results = Vec::new();
    for profile in profiles {
        let outcome = match profile.xtream {
            Some(xtream) => user_info(xtream, 5, profile.rate_limited).await,
            None => Outcome {
                error: Some("failed to create XtreamService".into()),
                ..Outcome::default()
            },
        };
        results.push(json!({"profile_id": profile.profile_id, "outcome": outcome}));
        if pause {
            // `usleep(rand(3000000, 5000000))`
            let jitter = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.subsec_nanos() as u64 % 2_000_001);
            tokio::time::sleep(Duration::from_micros(3_000_000 + jitter)).await;
        }
    }
    results
}

/// The category import `SyncXtreamSeries` was queued for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesOptions {
    pub playlist_id: i64,
    pub user_id: i64,
    pub category_id: i64,
    pub source_category_id: i64,
    /// The selected series ids (ignored with `import_all`).
    #[serde(default)]
    pub series: Vec<Value>,
    #[serde(default)]
    pub import_all: bool,
    pub batch_no: String,
    pub xtream: Xtream,
    #[serde(default)]
    pub rate_limited: bool,
    #[serde(default)]
    pub throttle: Throttle,
}

/// What the series import did, for the editor's callback.
#[derive(Debug, Default, Serialize)]
pub struct SeriesOutcome {
    /// The enabled series, in order, whose episodes the editor queues.
    pub enabled_series_ids: Vec<i64>,
    pub created: u64,
    pub updated: u64,
    pub skipped: u64,
    /// The account hit its rate limit: the remaining series were left.
    pub rate_limited: bool,
    pub cooldown_started: bool,
    pub promoted_url: Option<String>,
}

/// `SyncXtreamSeries::handle()` after the category is resolved. An error from the series
/// listing (`importAll`) fails the run, as it fails the PHP job.
pub async fn sync_series(options: &SeriesOptions, timezone: &TimeZone) -> laravel::Result<SeriesOutcome> {
    let session = Session::new(options.xtream.clone(), options.throttle.clone(), options.rate_limited);
    let mut outcome = SeriesOutcome::default();
    let finish = |mut outcome: SeriesOutcome| {
        outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
        outcome.promoted_url = session.promoted.lock().unwrap().clone();
        outcome
    };

    let series_ids: Vec<Value> = if options.import_all {
        let url = session.action_url("get_series", "category_id", &options.source_category_id.to_string());
        let listing = session
            .provider
            .throttled_task(|| session.call(&url, 60 * 15))
            .await
            .map_err(|_| laravel::Error::msg("Xtream account is rate limited"))?
            .map_err(laravel::Error::msg)?;
        match listing {
            Value::Array(items) => items
                .iter()
                .map(|item| item.get("series_id").cloned().unwrap_or(Value::Null))
                .collect(),
            Value::Object(items) => items
                .values()
                .map(|item| item.get("series_id").cloned().unwrap_or(Value::Null))
                .collect(),
            _ => Vec::new(),
        }
    } else {
        options.series.clone()
    };

    for series_id in series_ids {
        let id_text = json::to_string(&series_id);
        match sync_one(options, &session, &id_text, timezone).await {
            Ok(Some((id, enabled, created))) => {
                if created {
                    outcome.created += 1;
                } else {
                    outcome.updated += 1;
                }
                if enabled {
                    outcome.enabled_series_ids.push(id);
                }
            }
            Ok(None) => outcome.skipped += 1,
            Err(Step::RateLimited) => {
                tracing::warn!(
                    playlist_id = options.playlist_id,
                    category_id = options.source_category_id,
                    "SyncXtreamSeries: aborting remaining series, Xtream account is rate limited"
                );
                outcome.rate_limited = true;
                return Ok(finish(outcome));
            }
            Err(Step::Failed(message)) => {
                tracing::warn!(
                    series_id = id_text,
                    playlist_id = options.playlist_id,
                    "SyncXtreamSeries: skipping series due to error: {message}"
                );
                outcome.skipped += 1;
            }
        }
    }
    Ok(finish(outcome))
}

enum Step {
    RateLimited,
    Failed(String),
}

/// One series: created from `get_series_info` when the playlist doesn't have it, otherwise
/// flagged as seen. Its id, whether it's enabled, and whether it was created.
async fn sync_one(
    options: &SeriesOptions,
    session: &Session,
    series_id: &str,
    timezone: &TimeZone,
) -> Result<Option<(i64, bool, bool)>, Step> {
    let failed = |error: laravel::Error| Step::Failed(error.to_string());
    let stamp = wall_clock(Timestamp::now(), timezone);
    // `$playlist->series()->where('source_series_id', $seriesId)->first()`
    let existing: Option<(i64, bool)> = db::table("series")
        .filter(db::col("playlist_id").eq(options.playlist_id))
        .filter(db::col("source_series_id").eq(db::raw!("{series_id}::bigint")))
        .select(["id", "enabled"])
        .first::<(i64, bool)>()
        .await
        .map_err(failed)?;

    if let Some((id, enabled)) = existing {
        db::table("series")
            .filter(db::col("id").eq(id))
            .update(
                Values::new()
                    .set("new", false)
                    .set("source_category_id", options.source_category_id)
                    .set("import_batch_no", options.batch_no.as_str())
                    .set("updated_at", db::raw!("{stamp}::timestamp")),
            )
            .await
            .map_err(failed)?;
        return Ok(Some((id, enabled, false)));
    }

    let url = session.action_url("get_series_info", "series_id", series_id);
    let response = match session.provider.throttled_task(|| session.call(&url, 60)).await {
        Err(_) => return Err(Step::RateLimited),
        Ok(Err(message)) => return Err(Step::Failed(message)),
        Ok(Ok(response)) => response,
    };
    let info = response.get("info").cloned().unwrap_or(Value::Null);
    let field = |name: &str| info.get(name).filter(|value| !value.is_null());
    let text = |name: &str| field(name).map(json::to_string);
    // `$seriesInfo['name']`: a missing name throws and the series is skipped
    let Some(name) = text("name") else {
        return Err(Step::Failed("Undefined array key \"name\"".into()));
    };
    let release_date = text("releaseDate").or_else(|| text("release_date"));
    let rating_5based = field("rating_5based").map_or(0.0, php_float);
    // The `array` cast json_encode()s whatever the provider sent
    let backdrop = field("backdrop_path").map(json::json_encode_ascii);

    let id = db::table("series")
        .insert_get_id(
            Values::new()
                .set("enabled", true)
                .set("name", name)
                .set("source_series_id", db::raw!("{series_id}::bigint"))
                .set("source_category_id", options.source_category_id)
                .set("import_batch_no", options.batch_no.as_str())
                .set("user_id", options.user_id)
                .set("playlist_id", options.playlist_id)
                .set("category_id", options.category_id)
                .set(
                    "sort",
                    match text("num") {
                        Some(num) => db::raw!("{num}::numeric"),
                        None => db::raw!("null"),
                    },
                )
                .set("cover", text("cover"))
                .set("plot", text("plot"))
                .set("genre", text("genre"))
                .set("release_date", release_date)
                .set("cast", text("cast"))
                .set("director", text("director"))
                .set("rating", text("rating"))
                .set("rating_5based", rating_5based)
                .set(
                    "backdrop_path",
                    match backdrop {
                        Some(encoded) => db::raw!("{encoded}::jsonb"),
                        None => db::raw!("null"),
                    },
                )
                .set("youtube_trailer", text("youtube_trailer"))
                .set("updated_at", db::raw!("{stamp}::timestamp"))
                .set("created_at", db::raw!("{stamp}::timestamp")),
            "id",
        )
        .await
        .map_err(failed)?;
    Ok(Some((id, true, true)))
}

/// `(float) $value`.
fn php_float(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::Bool(value) => f64::from(u8::from(*value)),
        Value::String(value) => numbers::numeric(value).unwrap_or_else(|| leading_number(value)),
        _ => 0.0,
    }
}

/// PHP's float conversion of a leading-numeric string ("4.5 stars" is 4.5), else 0.
fn leading_number(value: &str) -> f64 {
    let value = value.trim_start();
    let mut end = 0;
    for (at, character) in value.char_indices() {
        let next = &value[..at + character.len_utf8()];
        if next.parse::<f64>().is_ok() || matches!(next, "-" | "+" | "." | "-." | "+.") {
            end = at + character.len_utf8();
        } else {
            break;
        }
    }
    value[..end].parse().unwrap_or(0.0)
}

/// `XtreamHealthService::checkAllUrls()`'s input: the account and its URLs in order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsHealthOptions {
    pub urls: Vec<String>,
    pub primary_url: String,
    pub username: String,
    pub password: String,
    pub user_agent: String,
    #[serde(default = "default_verify")]
    pub verify_tls: bool,
}

fn default_verify() -> bool {
    true
}

/// `checkAllUrls()`: each URL's `checkUrl()` in turn, with whether it is the primary.
pub async fn check_all_urls(options: &DnsHealthOptions) -> Vec<Value> {
    let mut results = Vec::new();
    for url in &options.urls {
        let (reachable, elapsed, error) = check_url(url, options).await;
        results.push(json!({
            "reachable": reachable,
            "response_time_ms": elapsed,
            "error": error,
            "url": url,
            "is_primary": *url == options.primary_url,
        }));
    }
    results
}

/// `checkUrl()`: `GET {url}/player_api.php?username=..&password=..` (5 second timeout);
/// reachable on a 200, otherwise the status or the failure as the error.
async fn check_url(url: &str, options: &DnsHealthOptions) -> (bool, i64, Option<String>) {
    let started = std::time::Instant::now();
    let verify = options.verify_tls;
    let request = laravel::http::client::get(format!(
        "{}/player_api.php?username={}&password={}",
        url.trim_end_matches('/'),
        rfc3986(&options.username),
        rfc3986(&options.password)
    ))
    .user_agent(&options.user_agent)
    .timeout(laravel::time::ToSpan::seconds(5))
    .configure_transport(move |transport| transport.tls_danger_accept_invalid_certs(!verify));
    let response = request.send().await;
    let elapsed = (started.elapsed().as_secs_f64() * 1000.0).round() as i64;
    match response {
        Ok(response) if response.status().as_u16() == 200 => (true, elapsed, None),
        Ok(response) => (false, elapsed, Some(format!("HTTP {}", response.status().as_u16()))),
        Err(laravel::http::client::Error::Status(response)) => {
            (false, elapsed, Some(format!("HTTP {}", response.status().as_u16())))
        }
        Err(error) => (false, elapsed, Some(error.to_string())),
    }
}

/// Guzzle's query encoding (RFC 3986: spaces as `%20`).
fn rfc3986(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_like_php() {
        assert_eq!(php_float(&json!("4.5")), 4.5);
        assert_eq!(php_float(&json!("4.5 stars")), 4.5);
        assert_eq!(php_float(&json!("")), 0.0);
        assert_eq!(php_float(&json!(3)), 3.0);
    }
}
