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
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::media::vod_metadata::{Session, Xtream};
use crate::playlist::import::provider::{Provider, Throttle};
use crate::support::app_time;
use crate::support::{json, url};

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
///
/// Only what [`status_fields`] keeps comes back.
pub async fn user_info(xtream: Xtream, timeout: i64, rate_limited: bool) -> Outcome {
    let url = format!(
        "{}/player_api.php?username={}&password={}",
        xtream.server, xtream.username, xtream.password
    );
    let session = Session::new(xtream, Throttle::default(), rate_limited);
    let mut outcome = Outcome::default();
    match session.call(&url, timeout).await {
        Ok(Ok(info)) => outcome.info = Some(status_fields(info)),
        Ok(Err(message)) => outcome.error = Some(message),
        Err(_) => outcome.error = Some("Xtream account is rate limited".into()),
    }
    outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
    outcome.promoted_url = session.promoted.lock().unwrap().clone();
    outcome
}

/// The parts of an account status response the editor uses. The rest is dropped, since the
/// response is stored on a source its owner can read.
pub fn status_fields(response: Value) -> Value {
    let Value::Object(mut fields) = response else {
        return Value::Array(Vec::new());
    };
    fields.retain(|key, _| key == "user_info" || key == "server_info");
    if fields.is_empty() {
        return Value::Array(Vec::new());
    }
    Value::Object(fields)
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
pub async fn refresh_profiles(profiles: &[ProfileCall], pause: bool) -> Vec<crate::playlist::profiles::Refreshed> {
    let mut results = Vec::new();
    for profile in profiles {
        let outcome = match profile.xtream.clone() {
            Some(xtream) => user_info(xtream, 5, profile.rate_limited).await,
            None => Outcome {
                error: Some("failed to create XtreamService".into()),
                ..Outcome::default()
            },
        };
        results.push(crate::playlist::profiles::Refreshed {
            profile_id: profile.profile_id,
            outcome,
        });
        if pause {
            // `usleep(rand(3000000, 5000000))`
            let jitter = laravel::now().subsec_nanosecond().unsigned_abs() as u64 % 2_000_001;
            laravel::task::sleep(Duration::from_micros(3_000_000 + jitter)).await;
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

/// What the series import did, for its finish.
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
            .call(&url, 60 * 15)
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
    let stamp = app_time::column(app_time::instant(), timezone);
    // `$playlist->series()->where('source_series_id', $seriesId)->first()`
    let existing: Option<(i64, bool)> = db::table("series")
        .filter(db::col("playlist_id").eq(options.playlist_id))
        // The provider's id as text, cast as Postgres reads it (a malformed one fails, as in PHP)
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
                    .set("updated_at", stamp),
            )
            .await
            .map_err(failed)?;
        return Ok(Some((id, enabled, false)));
    }

    let url = session.action_url("get_series_info", "series_id", series_id);
    let response = match session.call(&url, 60).await {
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
    let rating_5based = field("rating_5based").map_or(0.0, json::float);
    // The `array` cast json_encode()s whatever the provider sent; `jsonb` stores it as JSON
    let backdrop = field("backdrop_path").cloned();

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
                // The provider's text, cast as Postgres reads it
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
                .set("backdrop_path", backdrop)
                .set("youtube_trailer", text("youtube_trailer"))
                .set("updated_at", stamp)
                .set("created_at", stamp),
            "id",
        )
        .await
        .map_err(failed)?;
    Ok(Some((id, true, true)))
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
    /// Whether the URLs may be on private addresses (`network_guard::sources_reach_private()`).
    #[serde(default)]
    pub reach_private: bool,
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

/// `findWorkingUrl()`: the first of the URLs that answers.
pub async fn find_working_url(options: &DnsHealthOptions) -> Option<String> {
    for url in &options.urls {
        let (reachable, elapsed, error) = check_url(url, options).await;
        if reachable {
            tracing::info!("Xtream health check: {url} is reachable ({elapsed}ms)");
            return Some(url.clone());
        }
        tracing::warn!(
            error = error.as_deref().unwrap_or_default(),
            "Xtream health check: {url} is unreachable"
        );
    }
    None
}

/// `checkUrl()`: `GET {url}/player_api.php?username=..&password=..` (5 second timeout);
/// reachable on a 200, otherwise the status or the failure as the error.
async fn check_url(url: &str, options: &DnsHealthOptions) -> (bool, i64, Option<String>) {
    let started = std::time::Instant::now();
    let provider = Provider {
        user_agent: options.user_agent.clone(),
        verify_tls: options.verify_tls,
        throttle: Throttle::default(),
        reach_private: options.reach_private || crate::support::network_guard::private_sources_allowed().await,
    };
    let request = format!(
        "{}/player_api.php?username={}&password={}",
        url.trim_end_matches('/'),
        url::rawurlencode(&options.username),
        url::rawurlencode(&options.password)
    );
    let response = provider.fetch(&request, 5).await;
    let elapsed = (started.elapsed().as_secs_f64() * 1000.0).round() as i64;
    match response {
        Ok(response) if response.status().as_u16() == 200 => (true, elapsed, None),
        Ok(response) => (false, elapsed, Some(format!("HTTP {}", response.status().as_u16()))),
        Err(failed) => {
            let error = failed.status.map_or(failed.message, |status| format!("HTTP {status}"));
            (false, elapsed, Some(error))
        }
    }
}

/// `XtreamStatsFetched`: the account's cooldown after a 429, then the status stored and
/// cached five seconds (`storeStatus()`), or the cache entry cleared so the next run retries
/// (`fetchFailed()`). `context` is `{type: playlist|alias, id}`.
pub async fn finish_stats(context: &Value, xtream: &Xtream, outcome: &Outcome) -> laravel::Result<()> {
    let alias = context.get("type").and_then(Value::as_str) != Some("playlist");
    let (table, kind) = if alias {
        ("playlist_aliases", "alias")
    } else {
        ("playlists", "playlist")
    };
    let id = context.get("id").map_or(0, json::int);
    #[derive(db::FromRow)]
    struct Row {
        xtream_status: Option<Value>,
        xtream_config: Option<Value>,
    }
    let Some(row): Option<Row> = db::table(table)
        .filter(db::col("id").eq(id))
        .select(["xtream_status", "xtream_config"])
        .first()
        .await?
    else {
        return Ok(());
    };
    let cache_key = format!("{}:{id}:xtream_status", if alias { "a" } else { "p" });

    if outcome.cooldown_started {
        crate::playlist::xtream_connection::start_rate_limit_cooldown(xtream).await;
    }
    if let Some(error) = &outcome.error {
        crate::support::php_cache::forget_many(&[cache_key]).await;
        tracing::error!(error = %error, "Failed Xtream fetch for {kind} {id}");
        return Ok(());
    }

    // `userInfo() ?: []`, then `storeStatus()`'s `if (! empty($results))`
    let results = match outcome.info.clone() {
        Some(info @ (Value::Array(_) | Value::Object(_))) => info,
        Some(info) if json::truthy(&info) => Value::Array(vec![info]),
        _ => return Ok(()),
    };
    if results.as_array().is_some_and(Vec::is_empty) || results.as_object().is_some_and(serde_json::Map::is_empty) {
        return Ok(());
    }

    // `update(['xtream_status' => $results])` saves (and fires the model's events) only when
    // the array cast finds a change: the decoded values, keys in order
    let encoded = json::json_encode_ascii(&results);
    let unchanged = row
        .xtream_status
        .as_ref()
        .is_some_and(|stored| json::json_encode_ascii(&json::decoded_as_array(stored.clone())) == encoded);
    if !unchanged {
        let timezone = crate::support::settings::GeneralSettings::load().await?.timezone();
        let mut values = Values::new()
            .set("xtream_status", db::raw!("{encoded}::json"))
            .set("updated_at", app_time::now(&timezone));
        // The `updating` hooks: a default sync schedule (playlists) and no trailing slash on
        // the Xtream URL
        if let Some(Value::Object(mut config)) = row.xtream_config.clone()
            && let Some(url) = config
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.ends_with('/'))
        {
            let trimmed = url.trim_end_matches('/').to_owned();
            config.insert("url".into(), Value::String(trimmed));
            values = values.set("xtream_config", Value::Object(config));
        }
        if !alias {
            let interval: Option<String> = db::table("playlists")
                .filter(db::col("id").eq(id))
                .value("sync_interval")
                .await?;
            if interval.as_deref().is_none_or(crate::support::strings::falsy) {
                values = values.set("sync_interval", "0 0 * * *");
            }
        }
        db::table(table).filter(db::col("id").eq(id)).update(values).await?;
        if !alias {
            crate::playlist::profiles::playlist_updated(id).await?;
        }
    }
    crate::support::php_cache::put(&cache_key, &results, 5).await;
    Ok(())
}

/// `Playlist::xtreamStatus`'s getter: the status a fetch cached in the last five seconds, else
/// the stored one, queueing `UpdateXtreamStats` (`FetchXtreamStats`) to refresh it, at most once
/// while one is pending (the PHP job's `ShouldBeUnique`).
pub async fn current_status(playlist_id: i64, stored: Option<&Value>) -> laravel::Result<Option<Value>> {
    let key = format!("p:{playlist_id}:xtream_status");
    if let Some(cached) = crate::support::php_cache::get(&key).await {
        return Ok(Some(cached));
    }
    if crate::support::php_cache::add_number(&format!("{key}:queued"), 1, 5).await
        && let Some(xtream) = crate::playlist::xtream_connection::connection(playlist_id).await?
    {
        let rate_limited = crate::playlist::xtream_connection::is_rate_limited(&xtream).await;
        crate::jobs::FetchXtreamStats {
            unique_id: format!("p_{playlist_id}"),
            xtream,
            rate_limited,
            context: serde_json::json!({ "type": "playlist", "id": playlist_id }),
        }
        .dispatch()
        .await?;
    }
    Ok(stored.cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_like_php() {
        assert_eq!(json::float(&json!("4.5")), 4.5);
        assert_eq!(json::float(&json!("4.5 stars")), 4.5);
        assert_eq!(json::float(&json!("")), 0.0);
        assert_eq!(json::float(&json!(3)), 3.0);
    }
}
