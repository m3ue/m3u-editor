//! The sync pipeline's Series Metadata phase: `ProcessM3uImportSeriesEpisodes`' batches of
//! `Series::fetchMetadata()` (`get_series_info`, then the series' seasons and episodes).
//!
//! The editor counts the eligible series and sends the provider connection; it records a
//! promoted fallback URL or rate-limit cooldown, notifies and completes (or fails) the phase.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::php::{self, Key};
use crate::playlist_import::provider::Throttle;
use crate::playlist_import::sql::{self, column};
use crate::playlist_import::xtream::{set_progress, wall_clock};
use crate::vod_metadata::{RateLimited, Session, Xtream, blank, preserve_on_provider_refresh};

const BATCH_SIZE: usize = 100;
const JOBS_PER_CHAIN: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default)]
    pub throttle: Throttle,
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub processed: usize,
    /// The series whose fetch failed, which aborts the run as the batch's exception does.
    pub failed_series: Option<FailedSeries>,
    pub rate_limited: bool,
    pub cooldown_started: bool,
    pub promoted_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FailedSeries {
    pub id: i64,
    pub name: String,
}

enum Stop {
    Failed,
    RateLimited,
}

pub async fn sync(pool: &PgPool, options: &Options, timezone: &TimeZone) -> Result<Outcome, sqlx::Error> {
    let mut outcome = Outcome::default();
    let session = options
        .xtream
        .clone()
        .map(|xtream| Session::new(xtream, options.throttle.clone(), options.rate_limited));

    let mut after_id = 0_i64;
    let mut batches = 0;
    'batches: while batches * BATCH_SIZE < options.total {
        // `processBatch()`: the next 100 eligible series after the previous batch
        let ids: Vec<i64> = sqlx::query_scalar(
            "select \"id\" from \"series\" where \"user_id\" is not distinct from $1 \
             and (\"enabled\" = true or exists (select 1 from \"series_failovers\" where \"series_failovers\".\"series_failover_id\" = \"series\".\"id\")) \
             and \"playlist_id\" = $2 \
             and (\"last_metadata_fetch\" is null or \"last_modified\" is null or \"last_metadata_fetch\" < \"last_modified\" \
             or not exists (select * from \"episodes\" where \"series\".\"id\" = \"episodes\".\"series_id\" and \"episodes\".\"is_aio_failover_clone\" = false)) \
             and \"id\" > $3 order by \"id\" asc limit 100",
        )
        .bind(options.user_id)
        .bind(options.playlist_id)
        .bind(after_id)
        .fetch_all(pool)
        .await?;
        let Some(last) = ids.last() else { break };
        after_id = *last;

        for chunk in ids.chunks(10) {
            // `whereIn()->get()`: no ORDER BY, and the same `in (…)` list PHP binds, so the
            // planner returns the series in the order PHP gets them
            let placeholders: Vec<String> = (1..=chunk.len()).map(|index| format!("${index}")).collect();
            let statement = format!(
                "select \"id\", \"name\", \"is_custom\", \"source_series_id\", \"category_id\", \"metadata\"::text as \"metadata\", \
                 \"last_metadata_fetch\" is not null as \"fetched_before\", \
                 (\"last_metadata_fetch\" is not null and \"last_modified\" is not null and \"last_metadata_fetch\" >= \"last_modified\" \
                 and exists (select * from \"episodes\" where \"series\".\"id\" = \"episodes\".\"series_id\" and \"episodes\".\"is_aio_failover_clone\" = false)) as \"fresh\" \
                 from \"series\" where \"id\" in ({})",
                placeholders.join(", ")
            );
            let mut query = sqlx::query(sqlx::AssertSqlSafe(statement));
            for id in chunk {
                query = query.bind(*id);
            }
            let rows = query.fetch_all(pool).await?;
            for row in rows {
                // fetchMetadataForSeries(): custom and fresh series are skipped up front
                if row.get::<Option<bool>, _>("is_custom").unwrap_or(false) || row.get::<bool, _>("fresh") {
                    outcome.processed += 1;
                    continue;
                }
                let series = SeriesRow {
                    id: row.get("id"),
                    name: row.get::<Option<String>, _>("name").unwrap_or_default(),
                    source_series_id: row.get("source_series_id"),
                    category_id: row.get("category_id"),
                    metadata: decode(row.get("metadata")),
                    fetched_before: row.get("fetched_before"),
                };
                let result = match &session {
                    Some(session) => {
                        session
                            .provider
                            .throttled_task(|| fetch_series(pool, session, options, &series, timezone))
                            .await
                    }
                    None => Err(Stop::Failed),
                };
                match result {
                    Ok(()) => outcome.processed += 1,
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
            let _ = set_progress(
                pool,
                options.playlist_id,
                "series_progress",
                percent.min(99.0),
                timezone,
            )
            .await;
        }
    }

    if let Some(session) = &session {
        outcome.cooldown_started = session.cooldown_started.load(Ordering::SeqCst);
        outcome.promoted_url = session.promoted.lock().unwrap().clone();
    }
    Ok(outcome)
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
}

/// A decoded `array`-cast column.
fn decode(text: Option<String>) -> Value {
    text.and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(php::decoded_as_array)
        .unwrap_or(Value::Null)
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
        if !blank(Some(&value)) && !provider_owned.contains(&key.as_str()) {
            incoming.insert(key, value);
        }
    }
    Some(incoming)
}

/// `LocalMetadata::fillBlanks()`
fn fill_blanks(existing: &Value, mut incoming: Map<String, Value>) -> Map<String, Value> {
    for (key, value) in as_map(existing).unwrap_or_default() {
        if !blank(Some(&value)) && blank(incoming.get(&key)) {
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

/// `Str::orderedUuid()`: a time-ordered UUID (the first 48 bits are the milliseconds).
fn ordered_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let mut random = [0u8; 10];
    for chunk in random.chunks_mut(8) {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(millis);
        let bytes = hasher.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let time = format!("{:012x}", millis & 0xFFFF_FFFF_FFFF);
    format!(
        "{}-{}-4{}-{}{}-{}",
        &time[..8],
        &time[8..12],
        &hex[..3],
        ["8", "9", "a", "b"][(random[2] & 3) as usize],
        &hex[3..6],
        &hex[6..18]
    )
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(Timestamp::now(), timezone)
}

/// `Series::fetchMetadata()` for a stale series (the caller skips custom and fresh ones). Any
/// failure aborts the run, as the sync pipeline's batch does.
async fn fetch_series(
    pool: &PgPool,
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
    let result = fetch_and_store(pool, session, options, series, source_id, timezone).await;
    match result {
        Ok(Ok(())) => Ok(()),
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

async fn fetch_and_store(
    pool: &PgPool,
    session: &Session,
    options: &Options,
    series: &SeriesRow,
    source_id: i64,
    timezone: &TimeZone,
) -> Result<Result<(), String>, RateLimited> {
    let url = session.action_url("get_series_info", "series_id", &source_id.to_string());
    let detail = match session.call(&url, 60).await? {
        Ok(detail) => php::decoded_as_array(detail),
        Err(message) => return Ok(Err(message)),
    };
    if !matches!(detail, Value::Object(_) | Value::Array(_)) {
        return Ok(Err("getSeriesInfo() returned a non-array response".into()));
    }
    Ok(store(pool, session, options, series, &detail, timezone)
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result))
}

/// The writes after `getSeriesInfo()`: seasons, episodes, stale rows, then the series.
async fn store(
    pool: &PgPool,
    session: &Session,
    options: &Options,
    series: &SeriesRow,
    detail: &Value,
    timezone: &TimeZone,
) -> Result<Result<(), String>, sqlx::Error> {
    let empty = Value::Array(Vec::new());
    let seasons = get(detail, "seasons").unwrap_or(&empty);
    let info = get(detail, "info").cloned().unwrap_or_else(|| empty.clone());
    let episodes = get(detail, "episodes").unwrap_or(&empty);
    let batch_no = ordered_uuid();

    // `isset($info['last_modified']) && $info['last_modified']`
    let last_modified = match get(&info, "last_modified").filter(|value| !crate::stream_probe::stats_empty(value)) {
        Some(value) => {
            let seconds = match value {
                Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
                other => php::int(&php::to_string(other)),
            };
            Timestamp::from_second(seconds)
                .map(|at| wall_clock(at, timezone))
                .unwrap_or_else(|_| now(timezone))
        }
        None => wall_clock(
            Timestamp::now()
                .checked_add(laravel::time::SignedDuration::from_hours(24))
                .unwrap_or(Timestamp::now()),
            timezone,
        ),
    };

    let preserve_local = options.preserve_series_metadata && series.fetched_before;
    let Some(info_map) = as_map(&info) else {
        return Ok(Err("series info is not an array".into()));
    };
    let existing_metadata = as_map(&series.metadata).unwrap_or_default();
    let mut metadata = preserve_on_provider_refresh(existing_metadata, Some(info_map));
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
        let category_exists: bool = sqlx::query_scalar("select exists(select 1 from \"categories\" where \"id\" = $1)")
            .bind(category_id)
            .fetch_one(pool)
            .await?;
        if !category_exists {
            return Ok(Err("series category is missing".into()));
        }

        // Existing episodes keyed by provider id (local edits and TMDB fills are kept)
        let tmdb_filter = if preserve_local {
            ""
        } else {
            " and \"tmdb_id\" is not null"
        };
        let mut existing: HashMap<i64, ExistingEpisode> = HashMap::new();
        for row in sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"source_episode_id\", \"title\", \"added\", \"info\"::text as \"info\", \"tmdb_id\" from \"episodes\" \
             where \"episodes\".\"series_id\" = $1 and \"episodes\".\"series_id\" is not null and \"source_episode_id\" is not null{tmdb_filter} \
             and \"is_aio_failover_clone\" = false"
        )))
        .bind(series.id)
        .fetch_all(pool)
        .await?
        {
            existing.insert(
                row.get("source_episode_id"),
                (row.get("title"), row.get("added"), decode(row.get("info")), row.get("tmdb_id")),
            );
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
                pool,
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
            let mut rows: Vec<Vec<sql::Cell>> = Vec::new();
            let stamp = now(timezone);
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
                let id_text = php::to_string(id);
                let source_episode_id = php::int(&id_text);
                episode_ids_in_response.push(source_episode_id);
                let url = session.series_url(&id_text, &php::to_string(extension));

                let raw_title = get(episode, "title").map(php::to_string);
                let mut title = raw_title
                    .as_deref()
                    .and_then(|title| EPISODE_TITLE.captures(title))
                    .map(|captures| captures[1].to_string())
                    .filter(|title| !php::falsy(title));
                if title.is_none() {
                    title = match raw_title {
                        Some(title) => Some(title),
                        None => match get(episode, "episode_num") {
                            Some(number) => Some(format!("Episode {}", php::to_string(number))),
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
                episode_info.insert(
                    "tmdb_id".into(),
                    get(&episode_info_source, "tmdb_id")
                        .cloned()
                        .or_else(|| season_tmdb.clone())
                        .unwrap_or(Value::Null),
                );
                episode_info.insert("cover_big".into(), field("cover_big"));

                if let Some((existing_title, existing_added, existing_info, existing_tmdb)) =
                    existing.get(&source_episode_id)
                {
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

                let Some(episode_num) = get(episode, "episode_num").map(|number| php::int(&php::to_string(number)))
                else {
                    return Ok(Err("episode has no episode_num".into()));
                };
                rows.push(vec![
                    sql::text(title),
                    sql::int(source_episode_id),
                    sql::text(&batch_no),
                    options.user_id.map(|id| id.to_string()),
                    sql::int(options.playlist_id),
                    sql::int(series.id),
                    sql::int(season_id),
                    sql::int(episode_num),
                    sql::cell(extension),
                    sql::cell(episode.get("custom_sid").unwrap_or(&Value::Null)),
                    sql::cell(added.as_ref().unwrap_or(&Value::Null)),
                    sql::int(season_number),
                    sql::text(url),
                    sql::text(php::json_encode_ascii(&Value::Object(episode_info))),
                    sql::text(&stamp),
                    sql::text(&stamp),
                ]);
            }
            sql::upsert(
                pool,
                "episodes",
                &[
                    column("title", "varchar"),
                    column("source_episode_id", "bigint"),
                    column("import_batch_no", "varchar"),
                    column("user_id", "bigint"),
                    column("playlist_id", "bigint"),
                    column("series_id", "bigint"),
                    column("season_id", "bigint"),
                    column("episode_num", "integer"),
                    column("container_extension", "varchar"),
                    column("custom_sid", "varchar"),
                    column("added", "varchar"),
                    column("season", "integer"),
                    column("url", "text"),
                    column("info", "jsonb"),
                    column("created_at", "timestamp"),
                    column("updated_at", "timestamp"),
                ],
                &rows,
                &["source_episode_id", "playlist_id", "series_id"],
                &[
                    "title",
                    "import_batch_no",
                    "season_id",
                    "episode_num",
                    "container_extension",
                    "custom_sid",
                    "added",
                    "season",
                    "url",
                    "info",
                    "updated_at",
                ],
            )
            .await
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
        }

        // Episodes and seasons the provider no longer lists
        let mut transaction = pool.begin().await?;
        sqlx::query(
            "delete from \"episodes\" where \"episodes\".\"series_id\" = $1 and \"episodes\".\"series_id\" is not null \
             and \"season\" = any($2) and \"source_episode_id\" is not null and not (\"source_episode_id\" = any($3)) \
             and \"episodes\".\"is_aio_failover_clone\" = false",
        )
        .bind(series.id)
        .bind(&seasons_in_response)
        .bind(&episode_ids_in_response)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "delete from \"seasons\" where \"seasons\".\"series_id\" = $1 and \"seasons\".\"series_id\" is not null \
             and \"season_number\" = any($2) and not exists (select * from \"episodes\" where \"seasons\".\"id\" = \"episodes\".\"season_id\" \
             and \"episodes\".\"is_aio_failover_clone\" = false)",
        )
        .bind(series.id)
        .bind(&seasons_in_response)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
    }

    let stamp = now(timezone);
    sqlx::query(
        "update \"series\" set \"last_metadata_fetch\" = $1::timestamp, \"last_modified\" = $2::timestamp, \"metadata\" = $3::jsonb, \
         \"updated_at\" = $1::timestamp where \"id\" = $4",
    )
    .bind(&stamp)
    .bind(&last_modified)
    .bind(metadata.map(|metadata| php::json_encode_ascii(&Value::Object(metadata))))
    .bind(series.id)
    .execute(pool)
    .await?;
    Ok(Ok(()))
}

/// `resolveProviderSeasonInfo()`: the provider's season entry for a season number.
fn resolve_season_info(seasons: &Value, season_key: &Key) -> Value {
    let target = match season_key {
        Key::Int(number) => *number,
        Key::Str(name) => php::int(name),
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
        if php::int(&php::to_string(candidate)) == target {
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
    pool: &PgPool,
    series: &SeriesRow,
    options: &Options,
    category_id: i64,
    season_number: i64,
    season_info: &Value,
    batch_no: &str,
    preserve_local: bool,
    timezone: &TimeZone,
) -> Result<Result<i64, String>, sqlx::Error> {
    let field = |name: &str| get(season_info, name).cloned();
    let existing = sqlx::query(
        "select \"id\", \"name\", \"source_season_id\", \"episode_count\", \"cover\", \"cover_big\", \"metadata\"::text as \"metadata\" \
         from \"seasons\" where \"seasons\".\"series_id\" = $1 and \"seasons\".\"series_id\" is not null and \"season_number\" = $2 \
         order by \"season_number\" asc limit 1",
    )
    .bind(series.id)
    .bind(season_number as i32)
    .fetch_optional(pool)
    .await?;
    let stamp = now(timezone);
    let metadata_json = |metadata: &Value| php::json_encode_ascii(metadata);

    let Some(existing) = existing else {
        let name = field("name")
            .map(|name| php::to_string(&name))
            .unwrap_or_else(|| format!("Season {season_number:02}"));
        let id: i64 = sqlx::query_scalar(
            "insert into \"seasons\" (\"season_number\", \"name\", \"source_season_id\", \"episode_count\", \"cover\", \"cover_big\", \
             \"user_id\", \"playlist_id\", \"series_id\", \"category_id\", \"import_batch_no\", \"metadata\", \"updated_at\", \"created_at\") \
             values ($1, $2, $3::bigint, $4, $5, $6, $7, $8, $9, $10, $11, $12::jsonb, $13::timestamp, $13::timestamp) returning \"id\"",
        )
        .bind(season_number as i32)
        .bind(name)
        .bind(field("id").map(|id| php::to_string(&id)))
        .bind(field("episode_count").map(|count| php::int(&php::to_string(&count))).unwrap_or(0) as i32)
        .bind(field("cover").map(|cover| php::to_string(&cover)))
        .bind(field("cover_big").map(|cover| php::to_string(&cover)))
        .bind(options.user_id)
        .bind(options.playlist_id)
        .bind(series.id)
        .bind(category_id)
        .bind(batch_no)
        .bind(metadata_json(season_info))
        .bind(&stamp)
        .fetch_one(pool)
        .await?;
        return Ok(Ok(id));
    };

    let id: i64 = existing.get("id");
    let original_name: Option<String> = existing.get("name");
    let original_cover: Option<String> = existing.get("cover");
    let original_cover_big: Option<String> = existing.get("cover_big");
    let original_metadata = decode(existing.get("metadata"));
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());

    // mergeSeasonMetadata()
    let mut metadata =
        if season_info.as_array().is_some_and(Vec::is_empty) || season_info.as_object().is_some_and(Map::is_empty) {
            original_metadata.clone()
        } else {
            let mut merged = season_info.clone();
            if blank(get(&merged, "youtube_trailer"))
                && !blank(get(&original_metadata, "youtube_trailer"))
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
            .map(|name| php::to_string(&name))
            .or(original_name.clone())
    };
    let cover = if preserve_local && filled(&original_cover) {
        original_cover.clone()
    } else {
        field("cover")
            .map(|cover| php::to_string(&cover))
            .or(original_cover.clone())
    };
    let cover_big = if preserve_local && filled(&original_cover_big) {
        original_cover_big.clone()
    } else {
        field("cover_big")
            .map(|cover| php::to_string(&cover))
            .or(original_cover_big.clone())
    };
    let source_season_id = field("id").map(|id| php::to_string(&id)).or_else(|| {
        existing
            .get::<Option<i64>, _>("source_season_id")
            .map(|id| id.to_string())
    });
    let episode_count = field("episode_count")
        .map(|count| php::int(&php::to_string(&count)))
        .unwrap_or_else(|| {
            existing
                .get::<Option<i32>, _>("episode_count")
                .map(i64::from)
                .unwrap_or(0)
        });

    // The new batch number always differs, so Eloquent always saves
    sqlx::query(
        "update \"seasons\" set \"new\" = false, \"name\" = $1, \"source_season_id\" = $2::bigint, \"category_id\" = $3, \
         \"episode_count\" = $4, \"cover\" = $5, \"cover_big\" = $6, \"series_id\" = $7, \"import_batch_no\" = $8, \
         \"metadata\" = $9::jsonb, \"updated_at\" = $10::timestamp where \"id\" = $11",
    )
    .bind(name)
    .bind(source_season_id)
    .bind(category_id)
    .bind(episode_count as i32)
    .bind(cover)
    .bind(cover_big)
    .bind(series.id)
    .bind(batch_no)
    .bind((!metadata.is_null()).then(|| metadata_json(&metadata)))
    .bind(&stamp)
    .bind(id)
    .execute(pool)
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

    #[test]
    fn ordered_uuids_look_like_uuids() {
        let uuid = ordered_uuid();
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "4");
    }
}
