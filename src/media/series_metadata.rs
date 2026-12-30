//! The sync pipeline's Series Metadata phase: `ProcessM3uImportSeriesEpisodes`' batches of
//! `Series::fetchMetadata()` (`get_series_info`, then the series' seasons and episodes).
//!
//! The editor counts the eligible series and sends the provider connection; it records a
//! promoted fallback URL or rate-limit cooldown, notifies and completes (or fails) the phase.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;

use laravel::db::{self, col};
use laravel::model::{Columns, create, row, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::media::tmdb::enrichment;
use crate::media::vod_metadata::{RateLimited, Session, Xtream};
use crate::models::{Category, Episode, Season, Series};
use crate::playlist::import::provider::Throttle;
use crate::playlist::import::sql;
use crate::playlist::import::xtream::set_progress;
use crate::support::{app_time, json, json::Key, numbers, strings};

const BATCH_SIZE: usize = 100;

fn default_true() -> bool {
    true
}
const JOBS_PER_CHAIN: usize = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    #[serde(default)]
    pub user_id: Option<i64>,
    /// The eligible series `dispatchBatches()` counted.
    pub total: usize,
    #[serde(default)]
    pub xtream: Option<Xtream>,
    #[serde(default)]
    pub rate_limited: bool,
    #[serde(default)]
    pub preserve_series_metadata: bool,
    /// `$overwrite_existing`: every series is fetched (`needsMetadataRefresh(true)`), fresh or not.
    #[serde(default)]
    pub overwrite_existing: bool,
    /// A pipeline sync run aborts on the first failed series; outside it the batch moves on.
    #[serde(default = "default_true")]
    pub abort_on_failure: bool,
    #[serde(default)]
    pub throttle: Throttle,
    /// Named series (the fetch actions, `ProcessM3uImportSeriesEpisodes` with a series): each
    /// of them is fetched as `Series::fetchMetadata()` would, eligible or not, without the
    /// playlist's progress.
    #[serde(default)]
    pub series_ids: Option<Vec<i64>>,
    /// `fetchMetadata(refresh: true)` (an on-demand passthrough): fresh series are fetched
    /// too, and the series' own columns take the provider's values.
    #[serde(default)]
    pub refresh: bool,
    /// `fetchMetadata(preferTmdb: true)`: an enriched series keeps its TMDB-owned fields.
    #[serde(default)]
    pub prefer_tmdb: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Outcome {
    pub processed: usize,
    /// Series whose fetch failed in a run that carries on past them (counted in `processed`
    /// too), which the completion notification reports (#1939).
    #[serde(default)]
    pub failed: usize,
    /// The series whose fetch failed, which aborts the run as the batch's exception does.
    pub failed_series: Option<FailedSeries>,
    pub rate_limited: bool,
    pub cooldown_started: bool,
    pub promoted_url: Option<String>,
    /// Named series only: those `fetchMetadata()` returned true for, in id order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub succeeded_ids: Option<Vec<i64>>,
    /// Named series only: those it fetched from the provider (not fresh, custom or without a
    /// provider id), whose TMDB lookup and STRM sync the editor queues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_ids: Option<Vec<i64>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FailedSeries {
    pub id: i64,
    pub name: String,
}

enum Stop {
    Failed,
    /// The provider answered without the series: nothing was saved. It never aborts a run, as
    /// providers list series they have nothing for.
    Empty,
    RateLimited,
}

pub async fn sync(options: &Options, timezone: &TimeZone) -> laravel::Result<Outcome> {
    let mut outcome = Outcome::default();
    let session = options
        .xtream
        .clone()
        .map(|xtream| Session::new(xtream, options.throttle.clone(), options.rate_limited));
    if let Some(ids) = &options.series_ids {
        sync_named(options, ids, session.as_ref(), timezone, &mut outcome).await?;
        if let Some(session) = &session {
            outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
            outcome.promoted_url = session.promoted.lock().unwrap().clone();
        }
        return Ok(outcome);
    }

    let mut after_id = 0_i64;
    let mut batches = 0;
    'batches: while batches * BATCH_SIZE < options.total {
        // `processBatch()`: the next 100 eligible series after the previous batch
        let ids: Vec<i64> = eligible_series(options)
            .filter(Series::id.gt(after_id))
            .order_by(Series::id.asc())
            .limit(100)
            .pluck(Series::id)
            .await?;
        let Some(last) = ids.last() else { break };
        after_id = *last;

        for chunk in ids.chunks(10) {
            // `whereIn()->orderBy('id')->get()`: in id order, so the rows a fetch creates get the
            // same ids from run to run
            let rows = Series::query()
                .filter(Series::id.is_in(chunk.iter().copied()))
                .order_by(Series::id.asc())
                .get()
                .await?;
            for row in rows {
                // fetchMetadataForSeries(): custom and fresh series are skipped up front
                if row.is_custom.unwrap_or(false)
                    || (!options.overwrite_existing && !options.refresh && is_fresh(&row).await?)
                {
                    outcome.processed += 1;
                    continue;
                }
                let series = SeriesRow::from_model(row);
                let result = match &session {
                    Some(session) => fetch_series(session, options, &series, timezone).await,
                    None => Err(Stop::Failed),
                };
                match result {
                    Ok(()) => outcome.processed += 1,
                    // `fetchMetadataForSeries()` only throws in a pipeline sync run
                    Err(Stop::Failed | Stop::Empty) if !options.abort_on_failure => {
                        outcome.processed += 1;
                        outcome.failed += 1;
                    }
                    Err(Stop::Empty) => outcome.processed += 1,
                    Err(Stop::Failed) => {
                        outcome.failed_series = Some(FailedSeries {
                            id: series.id,
                            name: series.name.clone(),
                        });
                        break 'batches;
                    }
                    Err(Stop::RateLimited) => {
                        outcome.rate_limited = true;
                        break 'batches;
                    }
                }
            }
        }

        batches += 1;
        // CheckSeriesImportProgress after each chain of batches
        if batches % JOBS_PER_CHAIN == 0 {
            let processed = (batches * BATCH_SIZE).min(options.total);
            let percent = (processed as f64 / options.total.max(1) as f64 * 1000.0).round() / 10.0;
            let _ = set_progress(options.playlist_id, "series_progress", percent.min(99.0), timezone).await;
        }
    }

    if let Some(session) = &session {
        outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
        outcome.promoted_url = session.promoted.lock().unwrap().clone();
    }
    Ok(outcome)
}

/// Named series, one `Series::fetchMetadata()` after another in id order (custom series, those
/// without a provider id and fresh ones succeed without a fetch); a rate limit stops the rest.
async fn sync_named(
    options: &Options,
    ids: &[i64],
    session: Option<&Session>,
    timezone: &TimeZone,
    outcome: &mut Outcome,
) -> laravel::Result<()> {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut succeeded = Vec::new();
    let mut fetched = Vec::new();
    'chunks: for chunk in sorted.chunks(10) {
        let rows = Series::query()
            .filter(Series::id.is_in(chunk.iter().copied()) & Series::playlist_id.eq(options.playlist_id))
            .order_by(Series::id.asc())
            .get()
            .await?;
        for row in rows {
            outcome.processed += 1;
            if row.is_custom.unwrap_or(false)
                || row.source_series_id.is_none()
                || (!options.overwrite_existing && !options.refresh && is_fresh(&row).await?)
            {
                succeeded.push(row.id);
                continue;
            }
            let series = SeriesRow::from_model(row);
            let Some(session) = session else { continue };
            match fetch_series(session, options, &series, timezone).await {
                Ok(()) => {
                    succeeded.push(series.id);
                    fetched.push(series.id);
                }
                Err(Stop::Failed | Stop::Empty) => {}
                Err(Stop::RateLimited) => {
                    outcome.rate_limited = true;
                    break 'chunks;
                }
            }
        }
    }
    outcome.succeeded_ids = Some(succeeded);
    outcome.fetched_ids = Some(fetched);
    Ok(())
}

/// `ProcessM3uImportSeriesEpisodes`' eligible series: the playlist's enabled series (or
/// disabled ones serving as a failover) that were never fetched, changed since, or have no
/// episodes yet.
pub(crate) fn eligible_series(options: &Options) -> db::Builder<Series> {
    let owner = match options.user_id {
        Some(user_id) => Series::user_id.eq(user_id),
        None => Series::user_id.is_null(),
    };
    let failover =
        db::table("series_failovers").filter(col("series_failovers.series_failover_id").eq(col("series.id")));
    Series::query()
        .filter(owner)
        .filter(Series::enabled.eq(true) | db::exists(failover))
        .filter(Series::playlist_id.eq(options.playlist_id))
        .when(!options.overwrite_existing, |query| {
            query.filter(
                Series::last_metadata_fetch.is_null()
                    | Series::last_modified.is_null()
                    | col("last_metadata_fetch").lt(col("last_modified"))
                    | !db::exists(series_episodes()),
            )
        })
}

/// `$series->episodes()`, as a subquery correlated to the outer `series` row.
fn series_episodes() -> db::Builder<Episode> {
    Episode::query().filter(col("series.id").eq(col("episodes.series_id")) & Episode::is_aio_failover_clone.eq(false))
}

/// Fetched since the provider's last change, with episodes: `fetchMetadataForSeries()` skips it.
async fn is_fresh(series: &Series) -> laravel::Result<bool> {
    let (Some(fetched), Some(modified)) = (series.last_metadata_fetch, series.last_modified) else {
        return Ok(false);
    };
    if fetched < modified {
        return Ok(false);
    }
    Episode::query()
        .filter(Episode::series_id.eq(series.id) & Episode::is_aio_failover_clone.eq(false))
        .exists()
        .await
}

/// A stored episode's title, raw `added`, decoded info and TMDB id.
type ExistingEpisode = (Option<String>, Option<String>, Value, Option<i32>);

struct SeriesRow {
    id: i64,
    name: String,
    source_series_id: Option<i64>,
    category_id: Option<i64>,
    metadata: Value,
    fetched_before: bool,
    /// The columns a refresh may keep: their current values.
    columns: Map<String, Value>,
}

impl SeriesRow {
    fn from_model(row: Series) -> Self {
        let mut columns = Map::new();
        columns.insert("cover".into(), json_opt(row.cover));
        columns.insert("plot".into(), json_opt(row.plot));
        columns.insert("cast".into(), json_opt(row.cast));
        columns.insert("director".into(), json_opt(row.director));
        columns.insert("youtube_trailer".into(), json_opt(row.youtube_trailer));
        columns.insert("rating".into(), json_opt(row.rating));
        columns.insert(
            "rating_5based".into(),
            row.rating_5based.map_or(Value::Null, Value::from),
        );
        columns.insert("backdrop_path".into(), row.backdrop_path.unwrap_or(Value::Null));
        Self {
            id: row.id,
            name: row.name.unwrap_or_default(),
            source_series_id: row.source_series_id,
            category_id: row.category_id,
            metadata: decode(row.metadata),
            fetched_before: row.last_metadata_fetch.is_some(),
            columns,
        }
    }
}

fn json_opt(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}

/// A decoded `array`-cast column.
fn decode(value: Option<Value>) -> Value {
    value.map(json::decoded_as_array).unwrap_or(Value::Null)
}

/// A PHP array as an ordered map (a list's keys are its indexes).
fn as_map(value: &Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map.clone()),
        Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (index.to_string(), item.clone()))
                .collect(),
        ),
        _ => None,
    }
}

/// `$array[$key] ?? null`
fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    }
    .filter(|value| !value.is_null())
}

/// `LocalMetadata::keepLocal()`
fn keep_local(
    existing: &Value,
    incoming: Option<Map<String, Value>>,
    provider_owned: &[&str],
) -> Option<Map<String, Value>> {
    let existing = as_map(existing).unwrap_or_default();
    if existing.is_empty() {
        return incoming;
    }
    let mut incoming = incoming?;
    for (key, value) in existing {
        if !json::blank(Some(&value)) && !provider_owned.contains(&key.as_str()) {
            incoming.insert(key, value);
        }
    }
    Some(incoming)
}

/// An episode's stored info, less the season's TMDB id that imports before #2000 gave an
/// episode without one, which would otherwise be kept as a local edit.
fn without_season_tmdb(info: &Value, season_tmdb: Option<&Value>, episode_tmdb: Option<i32>) -> Value {
    let mut info = info.clone();
    let stored = get(&info, "tmdb_id").map(json::to_string);
    if stored.is_some()
        && stored == season_tmdb.map(json::to_string)
        && stored != episode_tmdb.map(|id| id.to_string())
        && let Some(info) = info.as_object_mut()
    {
        info.shift_remove("tmdb_id");
    }
    info
}

/// `LocalMetadata::fillBlanks()`
fn fill_blanks(existing: &Value, mut incoming: Map<String, Value>) -> Map<String, Value> {
    for (key, value) in as_map(existing).unwrap_or_default() {
        if !json::blank(Some(&value)) && json::blank(incoming.get(&key)) {
            incoming.insert(key, value);
        }
    }
    incoming
}

/// `Str::limit($value, 255, '')`: at most 255 columns wide (East Asian wide characters count
/// two, like `mb_strwidth()`), right-trimmed when cut.
fn limit_width(value: &str, limit: usize) -> String {
    let width = |character: char| -> usize {
        match character as u32 {
            0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD => 2,
            _ => 1,
        }
    };
    if value.chars().map(width).sum::<usize>() <= limit {
        return value.into();
    }
    let mut used = 0;
    let mut cut = String::new();
    for character in value.chars() {
        used += width(character);
        if used > limit {
            break;
        }
        cut.push(character);
    }
    cut.trim_end_matches([' ', '\t', '\n', '\r', '\0', '\x0B']).into()
}

static EPISODE_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"S[0-9]{2}E[0-9]{2} - (.*)").expect("valid pattern"));

/// `Series::fetchMetadata()` for a stale series (the caller skips custom and fresh ones). Any
/// failure aborts the run, as the sync pipeline's batch does.
async fn fetch_series(
    session: &Session,
    options: &Options,
    series: &SeriesRow,
    timezone: &TimeZone,
) -> Result<(), Stop> {
    let Some(source_id) = series.source_series_id else {
        tracing::warn!(
            series_id = series.id,
            "Series has no source_series_id; skipping provider metadata fetch."
        );
        return Ok(());
    };
    let result = fetch_and_store(session, options, series, source_id, timezone).await;
    match result {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => {
            tracing::warn!(series_id = series.id, source_id, "Provider returned no data for series");
            Err(Stop::Empty)
        }
        Ok(Err(message)) => {
            tracing::error!(series_id = series.id, "Failed to fetch metadata for series: {message}");
            Err(Stop::Failed)
        }
        Err(RateLimited) => {
            session.rate_limited.store(true, Ordering::SeqCst);
            Err(Stop::RateLimited)
        }
    }
}

/// Whether the provider had anything to save.
async fn fetch_and_store(
    session: &Session,
    options: &Options,
    series: &SeriesRow,
    source_id: i64,
    timezone: &TimeZone,
) -> Result<Result<bool, String>, RateLimited> {
    let url = session.action_url("get_series_info", "series_id", &source_id.to_string());
    let detail = match session.call(&url, 60).await? {
        Ok(detail) => json::decoded_as_array(detail),
        Err(message) => return Ok(Err(message)),
    };
    if !matches!(detail, Value::Object(_) | Value::Array(_)) {
        return Ok(Err("getSeriesInfo() returned a non-array response".into()));
    }
    if blank_info(get(&detail, "info")) && !get(&detail, "episodes").is_some_and(json::truthy) {
        return Ok(Ok(false));
    }
    Ok(store(session, options, series, &detail, timezone)
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result)
        .map(|()| true))
}

/// Whether the provider's `info` says nothing: missing, or every value blank.
fn blank_info(info: Option<&Value>) -> bool {
    match info {
        None => true,
        Some(info) => as_map(info).is_some_and(|info| info.values().all(|value| json::blank(Some(value)))),
    }
}

/// The writes after `getSeriesInfo()`: seasons, episodes, stale rows, then the series.
async fn store(
    session: &Session,
    options: &Options,
    series: &SeriesRow,
    detail: &Value,
    timezone: &TimeZone,
) -> laravel::Result<Result<(), String>> {
    let empty = Value::Array(Vec::new());
    let seasons = get(detail, "seasons").unwrap_or(&empty);
    let info = get(detail, "info").cloned().unwrap_or_else(|| empty.clone());
    let episodes = get(detail, "episodes").unwrap_or(&empty);
    let batch_no = strings::ordered_uuid(app_time::instant());

    // `isset($info['last_modified']) && $info['last_modified']`
    let last_modified =
        match get(&info, "last_modified").filter(|value| !crate::playlist::stream_probe::stats_empty(value)) {
            Some(value) => {
                let seconds = match value {
                    Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
                    other => numbers::int(&json::to_string(other)),
                };
                Timestamp::from_second(seconds)
                    .map(|at| app_time::wall_clock(at, timezone))
                    .unwrap_or_else(|_| app_time::now(timezone))
            }
            None => {
                let now = app_time::now(timezone);
                now.checked_add(laravel::time::SignedDuration::from_hours(24))
                    .unwrap_or(now)
            }
        };

    let preserve_local = options.preserve_series_metadata && series.fetched_before;
    let Some(info_map) = as_map(&info) else {
        return Ok(Err("series info is not an array".into()));
    };
    let existing_metadata = as_map(&series.metadata).unwrap_or_default();
    let preferred: &[&str] = if options.prefer_tmdb {
        &enrichment::PREFERRED_SERIES_METADATA_KEYS
    } else {
        &[]
    };
    // Episodes without the series' details leave those it has
    let no_info = blank_info(Some(&info));
    let refreshed_columns = (options.refresh && !no_info)
        .then(|| refresh_columns(series, &info, options.prefer_tmdb))
        .flatten();
    let mut metadata = if no_info && !existing_metadata.is_empty() {
        Some(existing_metadata)
    } else {
        enrichment::preserve_on_provider_refresh(&existing_metadata, Some(info_map), preferred)
    };
    if preserve_local {
        metadata = keep_local(&series.metadata, metadata, &["last_modified"]);
    }

    let Some(season_map) = as_map(episodes) else {
        return Ok(Err("series episodes are not an array".into()));
    };
    if !season_map.is_empty() {
        let Some(category_id) = series.category_id else {
            return Ok(Err("series has no category".into()));
        };
        let category_exists = Category::query().filter(Category::id.eq(category_id)).exists().await?;
        if !category_exists {
            return Ok(Err("series category is missing".into()));
        }

        // Existing episodes keyed by provider id (local edits and TMDB fills are kept)
        let mut existing_query = Episode::query().filter(
            Episode::series_id.eq(series.id)
                & Episode::series_id.is_not_null()
                & Episode::source_episode_id.is_not_null()
                & Episode::is_aio_failover_clone.eq(false),
        );
        if !preserve_local {
            existing_query = existing_query.filter(Episode::tmdb_id.is_not_null());
        }
        let mut existing: HashMap<i64, ExistingEpisode> = HashMap::new();
        for episode in existing_query.get().await? {
            if let Some(source_episode_id) = episode.source_episode_id {
                existing.insert(
                    source_episode_id,
                    (episode.title, episode.added, decode(episode.info), episode.tmdb_id),
                );
            }
        }

        let mut seasons_in_response = Vec::new();
        let mut episode_ids_in_response = Vec::new();
        for (season_key, season_episodes) in &season_map {
            let season_key = Key::from_php_string(season_key);
            let season_number = match &season_key {
                Key::Int(number) => *number,
                Key::Str(name) => return Ok(Err(format!("invalid season number \"{name}\""))),
            };
            seasons_in_response.push(season_number);
            let season_info = resolve_season_info(seasons, &season_key);
            let season_id = match upsert_season(
                series,
                options,
                category_id,
                season_number,
                &season_info,
                &batch_no,
                preserve_local,
                timezone,
            )
            .await?
            {
                Ok(id) => id,
                Err(message) => return Ok(Err(message)),
            };

            let Some(season_episodes) = as_map(season_episodes) else {
                return Ok(Err("season episodes are not an array".into()));
            };
            let season_tmdb = get(&season_info, "tmdb")
                .or_else(|| get(&season_info, "tmdb_id"))
                .cloned();
            let mut rows = Vec::new();
            let stamp = app_time::now(timezone);
            for episode in season_episodes.values() {
                if !matches!(episode, Value::Object(_) | Value::Array(_)) {
                    return Ok(Err("episode is not an array".into()));
                }
                let (Some(id), Some(extension)) = (
                    episode.get("id"),
                    episode.as_object().and_then(|map| map.get("container_extension")),
                ) else {
                    return Ok(Err("episode has no id or container_extension".into()));
                };
                let id_text = json::to_string(id);
                let source_episode_id = numbers::int(&id_text);
                episode_ids_in_response.push(source_episode_id);
                let url = session.series_url(&id_text, &json::to_string(extension));

                let raw_title = get(episode, "title").map(json::to_string);
                let mut title = raw_title
                    .as_deref()
                    .and_then(|title| EPISODE_TITLE.captures(title))
                    .map(|captures| captures[1].to_string())
                    .filter(|title| !strings::falsy(title));
                if title.is_none() {
                    title = match raw_title {
                        Some(title) => Some(title),
                        None => match get(episode, "episode_num") {
                            Some(number) => Some(format!("Episode {}", json::to_string(number))),
                            None => return Ok(Err("episode has no title or episode_num".into())),
                        },
                    };
                }
                let mut title = limit_width(&title.unwrap_or_default(), 255);
                let mut added = get(episode, "added").cloned();

                let episode_info_source = get(episode, "info").cloned().unwrap_or(Value::Null);
                let field = |name: &str| get(&episode_info_source, name).cloned().unwrap_or(Value::Null);
                let mut episode_info = Map::new();
                episode_info.insert("release_date".into(), field("release_date"));
                episode_info.insert(
                    "plot".into(),
                    get(&episode_info_source, "plot")
                        .or_else(|| get(&season_info, "plot"))
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                episode_info.insert("duration_secs".into(), field("duration_secs"));
                episode_info.insert("duration".into(), field("duration"));
                episode_info.insert("movie_image".into(), field("movie_image"));
                episode_info.insert(
                    "bitrate".into(),
                    get(&episode_info_source, "bitrate").cloned().unwrap_or(json!(0)),
                );
                episode_info.insert("rating".into(), field("rating"));
                episode_info.insert("season".into(), json!(season_number));
                // The episode's own ids only: its season's would name another title (#2000)
                episode_info.insert("tmdb_id".into(), field("tmdb_id"));
                if let Some(tvdb_id) = get(&episode_info_source, "tvdb_id") {
                    episode_info.insert("tvdb_id".into(), tvdb_id.clone());
                }
                episode_info.insert("cover_big".into(), field("cover_big"));

                if let Some((existing_title, existing_added, existing_info, existing_tmdb)) =
                    existing.get(&source_episode_id)
                {
                    let existing_info = &without_season_tmdb(existing_info, season_tmdb.as_ref(), *existing_tmdb);
                    if preserve_local {
                        if existing_title.as_deref().is_some_and(|title| !title.trim().is_empty()) {
                            title = existing_title.clone().unwrap_or_default();
                        }
                        if existing_added.as_deref().is_some_and(|added| !added.trim().is_empty()) {
                            added = existing_added.clone().map(Value::String);
                        }
                        episode_info = keep_local(
                            existing_info,
                            Some(episode_info),
                            &["season", "duration_secs", "duration", "bitrate"],
                        )
                        .unwrap_or_default();
                    } else if existing_tmdb.is_some() {
                        episode_info = fill_blanks(existing_info, episode_info);
                    }
                }

                let Some(episode_num) =
                    get(episode, "episode_num").map(|number| numbers::int(&json::to_string(number)))
                else {
                    return Ok(Err("episode has no episode_num".into()));
                };
                rows.push(row!(Episode {
                    title: Some(title),
                    source_episode_id: Some(source_episode_id),
                    import_batch_no: batch_no.clone(),
                    user_id: options.user_id,
                    playlist_id: options.playlist_id,
                    series_id: Some(series.id),
                    season_id: season_id,
                    episode_num: Some(episode_num as i32),
                    container_extension: sql::cell(extension),
                    custom_sid: sql::cell(episode.get("custom_sid").unwrap_or(&Value::Null)),
                    added: sql::cell(added.as_ref().unwrap_or(&Value::Null)),
                    season: Some(season_number as i32),
                    url: Some(url),
                    info: Some(Value::Object(episode_info)),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                }));
            }
            Episode::upsert(
                rows,
                (Episode::source_episode_id, Episode::playlist_id, Episode::series_id),
                RefreshedEpisodeColumns,
            )
            .await?;
        }

        // Episodes and seasons the provider no longer lists
        db::transaction(async |_| {
            Episode::query()
                .filter(
                    Episode::series_id.eq(series.id)
                        & Episode::series_id.is_not_null()
                        & Episode::season.is_in(seasons_in_response.iter().map(|season| *season as i32))
                        & Episode::source_episode_id.is_not_null()
                        & Episode::source_episode_id.is_not_in(episode_ids_in_response.iter().copied())
                        & Episode::is_aio_failover_clone.eq(false),
                )
                .delete()
                .await?;
            let season_episodes = Episode::query()
                .filter(col("seasons.id").eq(col("episodes.season_id")) & Episode::is_aio_failover_clone.eq(false));
            Season::query()
                .filter(
                    Season::series_id.eq(series.id)
                        & Season::series_id.is_not_null()
                        & Season::season_number.is_in(seasons_in_response.iter().map(|season| *season as i32))
                        & !db::exists(season_episodes),
                )
                .delete()
                .await?;
            Ok(())
        })
        .await?;
    }

    let stamp = app_time::now(timezone);
    update!(Series::query().filter(Series::id.eq(series.id)) {
        last_metadata_fetch: Some(stamp),
        last_modified: Some(last_modified),
        metadata: metadata.map(Value::Object),
        updated_at: Some(stamp),
    })
    .await?;
    if let Some(columns) = refreshed_columns {
        write_refreshed_columns(series.id, columns, stamp).await?;
    }
    Ok(Ok(()))
}

/// `fetchMetadata(refresh: true)`'s column update from the provider's info, less what an
/// enriched series keeps (`preferTmdb`) and the blank plot or cover TMDB filled.
fn refresh_columns(series: &SeriesRow, info: &Value, prefer_tmdb: bool) -> Option<Map<String, Value>> {
    if !json::truthy(info) {
        return None;
    }
    let field = |key: &str| {
        info.get(key)
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or(Value::Null)
    };
    let backdrop = match info.get("backdrop_path").filter(|value| !value.is_null()) {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
        Some(value) => value.clone(),
        None => Value::Array(Vec::new()),
    };
    let release_date = info
        .get("releaseDate")
        .filter(|value| !value.is_null())
        .or_else(|| info.get("release_date").filter(|value| !value.is_null()))
        .cloned()
        .unwrap_or(Value::Null);
    let mut update = Map::new();
    update.insert("name".into(), field("name"));
    update.insert("cover".into(), field("cover"));
    update.insert("plot".into(), field("plot"));
    update.insert("genre".into(), field("genre"));
    update.insert("release_date".into(), release_date);
    update.insert("cast".into(), field("cast"));
    update.insert("director".into(), field("director"));
    update.insert("rating".into(), field("rating"));
    update.insert(
        "rating_5based".into(),
        Value::from(
            info.get("rating_5based")
                .filter(|value| !value.is_null())
                .map_or(0.0, json::float),
        ),
    );
    update.insert("backdrop_path".into(), backdrop);
    update.insert("youtube_trailer".into(), field("youtube_trailer"));

    let current = as_map(&series.metadata).unwrap_or_default();
    if prefer_tmdb && enrichment::is_enriched(&current) {
        for column in enrichment::PREFERRED_SERIES_COLUMNS {
            if !json::blank(series.columns.get(column)) {
                update.remove(column);
            }
        }
    }
    if enrichment::is_tmdb_checked(&current) {
        for column in enrichment::TMDB_FILLED_KEYS {
            if update.contains_key(column)
                && json::blank(update.get(column))
                && !json::blank(series.columns.get(column))
            {
                update.remove(column);
            }
        }
    }
    Some(update)
}

/// Writes the refreshed columns (each as the editor's text, `null` where the provider sent
/// none).
async fn write_refreshed_columns(series_id: i64, columns: Map<String, Value>, stamp: Timestamp) -> laravel::Result<()> {
    let text = |key: &str| {
        columns
            .get(key)
            .map(|value| (!value.is_null()).then(|| json::to_string(value)))
    };
    let mut model = match Series::query().find(series_id).await? {
        Some(model) => model,
        None => return Ok(()),
    };
    let mut update = model.update().updated_at(Some(stamp));
    if let Some(name) = text("name") {
        update = update.name(name);
    }
    if let Some(cover) = text("cover") {
        update = update.cover(cover);
    }
    if let Some(plot) = text("plot") {
        update = update.plot(plot);
    }
    if let Some(genre) = text("genre") {
        update = update.genre(genre);
    }
    if let Some(release_date) = text("release_date") {
        update = update.release_date(release_date);
    }
    if let Some(cast) = text("cast") {
        update = update.cast(cast);
    }
    if let Some(director) = text("director") {
        update = update.director(director);
    }
    if let Some(rating) = text("rating") {
        update = update.rating(rating);
    }
    if let Some(rating) = columns.get("rating_5based") {
        update = update.rating_5based(Some(json::float(rating)));
    }
    if let Some(backdrop) = columns.get("backdrop_path") {
        update = update.backdrop_path((!backdrop.is_null()).then(|| backdrop.clone()));
    }
    if let Some(trailer) = text("youtube_trailer") {
        update = update.youtube_trailer(trailer);
    }
    update.await?;
    Ok(())
}

/// The columns `Episode::upsert()` refreshes on existing episodes. Model upserts take
/// mixed-type tuples of at most six columns, and this needs eleven.
struct RefreshedEpisodeColumns;

impl Columns<Episode> for RefreshedEpisodeColumns {
    fn names(self) -> Vec<&'static str> {
        vec![
            Episode::title.name(),
            Episode::import_batch_no.name(),
            Episode::season_id.name(),
            Episode::episode_num.name(),
            Episode::container_extension.name(),
            Episode::custom_sid.name(),
            Episode::added.name(),
            Episode::season.name(),
            Episode::url.name(),
            Episode::info.name(),
            Episode::updated_at.name(),
        ]
    }
}

/// A provider id bound into a `bigint` column, which PostgreSQL parses from its text.
fn bigint(value: &Value) -> Result<Option<i64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let text = json::to_string(value);
    text.trim()
        .parse()
        .map(Some)
        .map_err(|_| format!("invalid input syntax for type bigint: \"{text}\""))
}

/// `resolveProviderSeasonInfo()`: the provider's season entry for a season number.
fn resolve_season_info(seasons: &Value, season_key: &Key) -> Value {
    let target = match season_key {
        Key::Int(number) => *number,
        Key::Str(name) => numbers::int(name),
    };
    let entries: Vec<(String, Value)> = as_map(seasons).map(|map| map.into_iter().collect()).unwrap_or_default();
    let mut explicit = false;
    for (_, season) in &entries {
        if !matches!(season, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        let Some(candidate) = get(season, "season_number").or_else(|| get(season, "season")) else {
            continue;
        };
        explicit = true;
        if numbers::int(&json::to_string(candidate)) == target {
            return season.clone();
        }
    }
    if explicit {
        return json!([]);
    }
    let is_list = matches!(seasons, Value::Array(_));
    let key = match season_key {
        Key::Int(number) => number.to_string(),
        Key::Str(name) => name.clone(),
    };
    if !is_list && let Some(season @ (Value::Object(_) | Value::Array(_))) = get(seasons, &key) {
        return season.clone();
    }
    let ordered: Vec<&Value> = entries
        .iter()
        .map(|(_, season)| season)
        .filter(|season| matches!(season, Value::Object(_) | Value::Array(_)))
        .collect();
    usize::try_from(target - 1)
        .ok()
        .and_then(|index| ordered.get(index))
        .map(|season| (*season).clone())
        .unwrap_or_else(|| json!([]))
}

/// The series' season row for a number: created, or updated from the provider's entry.
#[allow(clippy::too_many_arguments)]
async fn upsert_season(
    series: &SeriesRow,
    options: &Options,
    category_id: i64,
    season_number: i64,
    season_info: &Value,
    batch_no: &str,
    preserve_local: bool,
    timezone: &TimeZone,
) -> laravel::Result<Result<i64, String>> {
    let field = |name: &str| get(season_info, name).cloned();
    let existing = Season::query()
        .filter(
            Season::series_id.eq(series.id)
                & Season::series_id.is_not_null()
                & Season::season_number.eq(season_number as i32),
        )
        .order_by(Season::season_number.asc())
        .first()
        .await?;
    let stamp = app_time::now(timezone);

    let Some(existing) = existing else {
        let name = field("name")
            .map(|name| json::to_string(&name))
            .unwrap_or_else(|| format!("Season {season_number:02}"));
        let source_season_id = match field("id").map(|id| bigint(&id)).transpose() {
            Ok(id) => id.flatten(),
            Err(message) => return Ok(Err(message)),
        };
        let created = create!(Season {
            season_number: Some(season_number as i32),
            name: name,
            source_season_id: source_season_id,
            episode_count: Some(
                field("episode_count")
                    .map(|count| numbers::int(&json::to_string(&count)))
                    .unwrap_or(0) as i32
            ),
            cover: field("cover").map(|cover| json::to_string(&cover)),
            cover_big: field("cover_big").map(|cover| json::to_string(&cover)),
            user_id: options.user_id,
            playlist_id: options.playlist_id,
            series_id: Some(series.id),
            category_id: Some(category_id),
            import_batch_no: batch_no.to_string(),
            metadata: Some(season_info.clone()),
            updated_at: Some(stamp),
            created_at: Some(stamp),
        })
        .await?;
        return Ok(Ok(created.id));
    };

    let id = existing.id;
    let original_name = Some(existing.name.clone());
    let original_cover = existing.cover.clone();
    let original_cover_big = existing.cover_big.clone();
    let original_metadata = decode(existing.metadata.clone());
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());

    // mergeSeasonMetadata()
    let mut metadata =
        if season_info.as_array().is_some_and(Vec::is_empty) || season_info.as_object().is_some_and(Map::is_empty) {
            original_metadata.clone()
        } else {
            let mut merged = season_info.clone();
            if json::blank(get(&merged, "youtube_trailer"))
                && !json::blank(get(&original_metadata, "youtube_trailer"))
                && let Value::Object(map) = &mut merged
            {
                map.insert("youtube_trailer".into(), original_metadata["youtube_trailer"].clone());
            }
            merged
        };
    if preserve_local {
        metadata = keep_local(&original_metadata, as_map(&metadata), &[])
            .map(Value::Object)
            .unwrap_or(Value::Null);
    }

    let name = if preserve_local && filled(&original_name) {
        original_name.clone()
    } else {
        field("name")
            .map(|name| json::to_string(&name))
            .or(original_name.clone())
    };
    let cover = if preserve_local && filled(&original_cover) {
        original_cover.clone()
    } else {
        field("cover")
            .map(|cover| json::to_string(&cover))
            .or(original_cover.clone())
    };
    let cover_big = if preserve_local && filled(&original_cover_big) {
        original_cover_big.clone()
    } else {
        field("cover_big")
            .map(|cover| json::to_string(&cover))
            .or(original_cover_big.clone())
    };
    let source_season_id = match field("id") {
        Some(id) => match bigint(&id) {
            Ok(id) => id,
            Err(message) => return Ok(Err(message)),
        },
        None => existing.source_season_id,
    };
    let episode_count = field("episode_count")
        .map(|count| numbers::int(&json::to_string(&count)))
        .unwrap_or_else(|| existing.episode_count.map(i64::from).unwrap_or(0));

    // `$playlistSeason->update($seasonUpdate)`: the new batch number always differs, so it saves
    let mut season = existing;
    season
        .update()
        .new(false)
        .name(name.unwrap_or_default())
        .source_season_id(source_season_id)
        .category_id(Some(category_id))
        .episode_count(Some(episode_count as i32))
        .cover(cover)
        .cover_big(cover_big)
        .series_id(Some(series.id))
        .import_batch_no(batch_no.to_string())
        .metadata((!metadata.is_null()).then_some(metadata))
        .updated_at(Some(stamp))
        .await?;
    Ok(Ok(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_titles_by_display_width() {
        assert_eq!(limit_width("abc ", 3), "abc");
        assert_eq!(limit_width("日本語", 4), "日本");
        assert_eq!(limit_width("short", 255), "short");
    }

    #[test]
    fn resolves_season_entries_like_php() {
        let seasons = json!([{"season_number": 2, "name": "Two"}, {"season_number": 1, "name": "One"}]);
        assert_eq!(resolve_season_info(&seasons, &Key::Int(1))["name"], "One");
        assert_eq!(resolve_season_info(&seasons, &Key::Int(3)), json!([]));
        let positional = json!([{"name": "A"}, {"name": "B"}]);
        assert_eq!(resolve_season_info(&positional, &Key::Int(2))["name"], "B");
    }
}
