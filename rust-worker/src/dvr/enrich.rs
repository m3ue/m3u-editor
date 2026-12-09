//! `DvrMetadataEnricherService`: a finished recording's show and episode metadata from TMDB
//! (with an API key) or TVMaze, and its season and episode numbers when the EPG left them out.
//!
//! - Pass 1: the show (TMDB, else TVMaze), kept under `metadata.tmdb` / `metadata.tvmaze`.
//! - Pass 2: season and episode parsed from the stored `episode_num`.
//! - Pass 2b: season, episode and title from a "S01 E06 Title" description prefix.
//! - Pass 2.5: season and episode from the one TMDB episode that aired that day.
//! - Pass 3: the episode itself, under `metadata.tmdb_episode` / `metadata.tvmaze_episode`.
//!
//! Lookups are cached in the editor's cache (24 hours, confirmed misses for 1 hour) under its
//! keys, so both apps share them.

use std::sync::LazyLock;

use laravel::db::{self, Values};
use laravel::http::client;
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::programmes::normalize;
use super::recording::{Recording, Setting};
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, hash, html_entities, json, php_cache, strings, url};

const TMDB_BASE_URL: &str = "https://api.themoviedb.org/3";
const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p/w500";
const TMDB_STILL_BASE: &str = "https://image.tmdb.org/t/p/w300";
const TVMAZE_BASE_URL: &str = "https://api.tvmaze.com";
const CACHE_TTL_SECONDS: i64 = 86_400;
const CACHE_MISS_TTL_SECONDS: i64 = 3_600;

/// A lookup's outcome: a match (cached), a confirmed miss (cached as `false`), or a transient
/// failure that isn't cached so the next run asks again.
enum Lookup {
    Found(Value),
    Miss,
    Failed,
}

/// `enrich()`
pub async fn enrich(recording: &Recording, setting: Option<&Setting>, timezone: &TimeZone) -> laravel::Result<()> {
    let tmdb_key = tmdb_api_key(setting).await?;
    let mut enriched = false;

    // Pass 1: show-level metadata
    if let Some(key) = &tmdb_key {
        recording.set_step(Some("Fetching TMDB metadata"), timezone).await?;
        match enrich_from_tmdb(recording, key, timezone).await {
            Ok(found) => enriched = found,
            Err(error) => pass_failed(recording, "TMDB", &error),
        }
    }
    if !enriched {
        recording.set_step(Some("Fetching TVMaze metadata"), timezone).await?;
        match enrich_from_tvmaze(recording, timezone).await {
            Ok(found) => enriched = found,
            Err(error) => pass_failed(recording, "TVMaze", &error),
        }
    }
    if !enriched {
        ::tracing::info!(
            recording_id = recording.id,
            title = %recording.title,
            "DVR metadata: no show-level metadata found for recording {} - proceeding without enrichment",
            recording.id
        );
    }

    // Pass 2: season/episode backfill from the stored episode_num
    let recording = refresh(recording.id).await?;
    backfill_season_episode(&recording, timezone).await?;

    // Pass 2b: description-prefix backfill
    let recording = refresh(recording.id).await?;
    if recording.season.is_none() || recording.episode.is_none() {
        backfill_from_description(&recording, timezone).await?;
    }

    // Pass 2.5: air-date episode resolution
    let recording = refresh(recording.id).await?;
    if let Some(key) = &tmdb_key
        && recording.season.is_none()
        && recording.episode.is_none()
    {
        resolve_season_episode_from_air_date(&recording, key, timezone).await?;
    }

    // Pass 3: episode-level metadata, once both numbers are known
    if recording.season.is_some() && recording.episode.is_some() {
        let recording = refresh(recording.id).await?;
        enrich_episode_level(&recording, tmdb_key.as_deref(), timezone).await?;
    }
    Ok(())
}

/// `$recording->refresh()`
async fn refresh(id: i64) -> laravel::Result<Recording> {
    Recording::query()
        .find(id)
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("No query results for model [App\\Models\\DvrRecording] {id}")))
}

/// `$recording->update($values)`, with its `updated_at`.
async fn update(id: i64, values: Values, timezone: &TimeZone) -> laravel::Result<()> {
    Recording::query()
        .filter(Recording::id.eq(id))
        .update_values(values.set("updated_at", app_time::column(app_time::instant(), timezone)))
        .await?;
    Ok(())
}

/// The recording's `metadata` as an array (`$recording->metadata ?? []`).
fn metadata(recording: &Recording) -> Map<String, Value> {
    match &recording.metadata {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

/// `$recording->update(['metadata' => $metadata])`: the `array` cast's `json_encode()` text in
/// the plain json column, written only when it changed (as Eloquent skips a clean model).
async fn save_metadata(
    recording: &Recording,
    metadata: Map<String, Value>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let metadata = Value::Object(metadata);
    if recording.metadata.as_ref() == Some(&metadata) {
        return Ok(());
    }
    let encoded = json::json_encode_ascii(&metadata);
    update(
        recording.id,
        Values::new().set("metadata", db::raw!("{encoded}::json")),
        timezone,
    )
    .await
}

/// Season and episode updates (`$recording->update($updates)`), skipping empty ones.
fn numbers(season: Option<i64>, episode: Option<i64>) -> Values {
    let mut values = Values::new();
    if let Some(season) = season {
        values = values.set("season", season as i16);
    }
    if let Some(episode) = episode {
        values = values.set("episode", episode as i16);
    }
    values
}

// Pass 2

/// `backfillSeasonEpisode()`: missing numbers parsed from `epg_programme_data.episode_num`.
async fn backfill_season_episode(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    if recording.season.is_some() && recording.episode.is_some() {
        return Ok(());
    }
    let raw = recording
        .epg_programme_data
        .as_ref()
        .and_then(|data| data.get("episode_num"))
        .filter(|raw| json::truthy(raw))
        .map(json::to_string);
    let Some(raw) = raw else {
        return Ok(());
    };
    let (season, episode) = normalize::from_raw(&raw);
    let season = season.filter(|_| recording.season.is_none());
    let episode = episode.filter(|_| recording.episode.is_none());
    if season.is_none() && episode.is_none() {
        return Ok(());
    }
    update(recording.id, numbers(season, episode), timezone).await?;
    ::tracing::info!(
        recording_id = recording.id,
        season = season.or(recording.season.map(i64::from)),
        episode = episode.or(recording.episode.map(i64::from)),
        "DVR metadata: backfilled season/episode for recording {} from episode_num '{raw}'",
        recording.id
    );
    Ok(())
}

// Pass 2b

/// `backfillFromDescription()`: numbers and the episode title from a description prefix, the
/// prefix then cut from the description.
async fn backfill_from_description(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    let description = recording.description.clone().unwrap_or_default();
    if strings::trim(&description).is_empty() {
        return Ok(());
    }
    let (season, episode, title) = normalize::from_description(&description);
    if season.is_none() && episode.is_none() {
        return Ok(());
    }

    let season = season.filter(|_| recording.season.is_none());
    let episode = episode.filter(|_| recording.episode.is_none());
    let subtitle = title.filter(|_| strings::trim(recording.subtitle.as_deref().unwrap_or("")).is_empty());
    let stripped = strip_description_prefix(&description).filter(|stripped| *stripped != description);
    if season.is_none() && episode.is_none() && subtitle.is_none() && stripped.is_none() {
        return Ok(());
    }

    let mut values = numbers(season, episode);
    if let Some(subtitle) = &subtitle {
        values = values.set("subtitle", subtitle.clone());
    }
    if let Some(stripped) = stripped {
        values = values.set("description", stripped);
    }
    update(recording.id, values, timezone).await?;
    ::tracing::info!(
        recording_id = recording.id,
        season = season.or(recording.season.map(i64::from)),
        episode = episode.or(recording.episode.map(i64::from)),
        subtitle = subtitle,
        "DVR metadata: backfilled season/episode for recording {} from description prefix",
        recording.id
    );
    Ok(())
}

/// `stripDescriptionPrefix()`: the description after its "S01 E06 Title" line, `None` when
/// no prefix matches or nothing follows it.
fn strip_description_prefix(description: &str) -> Option<String> {
    static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
        [
            r"/^\s*S\d{1,3}\s*E\d{1,3}\b\s*[:.\-\x{2013}\x{2014}]?\s*[^\r\n.\x{2013}\x{2014}]*[.\x{2013}\x{2014}]?\s*\n?/iu",
            r"/^\s*\d{1,3}x\d{1,3}\b\s*[:.\-\x{2013}\x{2014}]?\s*[^\r\n.\x{2013}\x{2014}]*[.\x{2013}\x{2014}]?\s*\n?/iu",
            r"/^\s*Season\s+\d{1,3}\s*[,:]?\s+Episode\s+\d{1,3}\b\s*[:.\-\x{2013}\x{2014}]?\s*[^\r\n.\x{2013}\x{2014}]*[.\x{2013}\x{2014}]?\s*\n?/iu",
            r"/^\s*Ep(?:isode)?\.?\s+\d{1,3}\b\s*[:.\-\x{2013}\x{2014}]?\s*[^\r\n.\x{2013}\x{2014}]*[.\x{2013}\x{2014}]?\s*\n?/iu",
        ]
        .into_iter()
        .map(|pattern| Pattern::compile(pattern).expect("valid pattern"))
        .collect()
    });
    for pattern in PATTERNS.iter() {
        if let Some(groups) = pattern.groups(description) {
            let remainder = description[groups[0].len()..].trim_start_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
            return (!remainder.is_empty()).then(|| remainder.to_string());
        }
    }
    None
}

// Pass 3

/// `enrichEpisodeLevel()`: the episode's plot, still and air date, from TMDB with the show's
/// TMDB id, else TVMaze with its TVMaze id.
async fn enrich_episode_level(
    recording: &Recording,
    tmdb_key: Option<&str>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let mut metadata = metadata(recording);
    let (season, episode) = (
        i64::from(recording.season.unwrap_or_default()),
        i64::from(recording.episode.unwrap_or_default()),
    );
    let mut episode_enriched = false;

    let tmdb_show_id = nested(&metadata, "tmdb", "id").filter(|id| json::truthy(id)).cloned();
    if let (Some(key), Some(show_id)) = (tmdb_key, &tmdb_show_id)
        && nested(&metadata, "tmdb", "type").and_then(Value::as_str) == Some("tv")
    {
        recording
            .set_step(Some("Fetching TMDB episode metadata"), timezone)
            .await?;
        match fetch_tmdb_episode(json::int(show_id), season, episode, key).await {
            Ok(Some(data)) => {
                metadata.insert("tmdb_episode".into(), data);
                save_metadata(recording, metadata.clone(), timezone).await?;
                episode_enriched = true;
                ::tracing::debug!(tmdb_show_id = %show_id, season, episode, "DVR metadata: TMDB episode metadata applied for recording {}", recording.id);
            }
            Ok(None) => {}
            Err(error) => ::tracing::warn!(
                "DVR metadata: TMDB episode fetch failed for recording {}: {error}",
                recording.id
            ),
        }
    }

    if !episode_enriched && let Some(show_id) = nested(&metadata, "tvmaze", "id").filter(|id| json::truthy(id)).cloned()
    {
        recording
            .set_step(Some("Fetching TVMaze episode metadata"), timezone)
            .await?;
        match fetch_tvmaze_episode(json::int(&show_id), season, episode).await {
            Ok(Some(data)) => {
                metadata.insert("tvmaze_episode".into(), data);
                save_metadata(recording, metadata, timezone).await?;
                ::tracing::debug!(tvmaze_show_id = %show_id, season, episode, "DVR metadata: TVMaze episode metadata applied for recording {}", recording.id);
            }
            Ok(None) => {}
            Err(error) => ::tracing::warn!(
                "DVR metadata: TVMaze episode fetch failed for recording {}: {error}",
                recording.id
            ),
        }
    }
    Ok(())
}

/// `$bag[$outer][$inner]`, when set.
fn nested<'a>(bag: &'a Map<String, Value>, outer: &str, inner: &str) -> Option<&'a Value> {
    bag.get(outer)?.get(inner).filter(|value| !value.is_null())
}

// Pass 1

/// `normalizeSearchTitle()`: decorations outside Latin (superscripts, emoji) removed and
/// whitespace collapsed, as the providers search.
pub fn normalize_search_title(title: &str) -> String {
    static DECORATIONS: LazyLock<Pattern> =
        LazyLock::new(|| Pattern::compile(r"/[^\x{0000}-\x{024F}\s]/u").expect("valid pattern"));
    static SPACES: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\s{2,}/").expect("valid pattern"));
    let normalized = DECORATIONS.replace_all(title, "").unwrap_or_else(|| title.to_string());
    let collapsed = SPACES.replace_all(&normalized, " ").unwrap_or_default();
    strings::trim(&collapsed).to_string()
}

/// A cached show lookup (`Cache::has()` then `Cache::get()`, or the fetch cached by its
/// outcome): the match, or `None`.
async fn cached_show(
    cache_key: &str,
    fetch: impl Future<Output = Result<Lookup, String>>,
) -> Result<Option<Value>, String> {
    let data = match php_cache::get(cache_key).await {
        Some(data) => data,
        None => match fetch.await? {
            Lookup::Found(data) => {
                php_cache::put(cache_key, &data, CACHE_TTL_SECONDS).await;
                data
            }
            Lookup::Miss => {
                php_cache::put(cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
                return Ok(None);
            }
            Lookup::Failed => return Ok(None),
        },
    };
    Ok(json::truthy(&data).then_some(data))
}

/// `enrichFromTmdb()`
async fn enrich_from_tmdb(recording: &Recording, api_key: &str, timezone: &TimeZone) -> Result<bool, String> {
    let title = normalize_search_title(&recording.title);
    let Some(data) = cached_show(&format!("dvr.tmdb.{}", hash::md5(&title)), fetch_tmdb(&title, api_key)).await? else {
        return Ok(false);
    };
    let tmdb_id = data.get("id").cloned();
    let mut metadata = metadata(recording);
    metadata.insert("tmdb".into(), data);
    save_metadata(recording, metadata, timezone)
        .await
        .map_err(|error| error.to_string())?;
    ::tracing::debug!(title, tmdb_id = ?tmdb_id, "DVR metadata: TMDB enrichment applied for recording {}", recording.id);
    Ok(true)
}

/// `fetchTmdb()`: TV first (most recordings are TV), where only an exact title wins outright,
/// then movies, whose exact title beats a fuzzy TV match.
async fn fetch_tmdb(title: &str, api_key: &str) -> Result<Lookup, String> {
    let query = [("api_key", api_key.to_string()), ("query", title.to_string())];
    let response = get(&format!("{TMDB_BASE_URL}/search/tv"), &query).await?;
    if !response.successful() {
        return Ok(Lookup::Failed);
    }

    let mut tv_data = None;
    let results = response.results();
    if !results.is_empty() {
        let found = best_tmdb_result(&results, title, "tv");
        let data = json!({
            "id": found.get("id").cloned().unwrap_or(Value::Null),
            "type": "tv",
            "name": first_set(found, &["name", "title"]).unwrap_or_else(|| json!(title)),
            "overview": first_set(found, &["overview"]),
            "poster_url": image(found, "poster_path", TMDB_IMAGE_BASE),
            "backdrop_url": image(found, "backdrop_path", TMDB_IMAGE_BASE),
            "first_air_date": first_set(found, &["first_air_date"]),
        });
        if is_exact_tmdb_title(found, title, "tv") {
            return Ok(Lookup::Found(data));
        }
        tv_data = Some(data);
    }

    let response = get(&format!("{TMDB_BASE_URL}/search/movie"), &query).await?;
    if !response.successful() {
        // Keep the TV match, or nothing so nothing is cached
        return Ok(tv_data.map_or(Lookup::Failed, Lookup::Found));
    }
    let results = response.results();
    if !results.is_empty() {
        let found = best_tmdb_result(&results, title, "movie");
        if let Some(tv_data) = tv_data
            && !is_exact_tmdb_title(found, title, "movie")
        {
            return Ok(Lookup::Found(tv_data));
        }
        return Ok(Lookup::Found(json!({
            "id": found.get("id").cloned().unwrap_or(Value::Null),
            "type": "movie",
            "name": first_set(found, &["title"]).unwrap_or_else(|| json!(title)),
            "overview": first_set(found, &["overview"]),
            "poster_url": image(found, "poster_path", TMDB_IMAGE_BASE),
            "backdrop_url": image(found, "backdrop_path", TMDB_IMAGE_BASE),
            "release_date": first_set(found, &["release_date"]),
        })));
    }
    Ok(tv_data.map_or(Lookup::Miss, Lookup::Found))
}

/// `$value[$a] ?? $value[$b] ?? ...`
fn first_set(value: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .find_map(|key| value.get(*key).filter(|found| !found.is_null()).cloned())
}

/// `isset($value[$key]) ? $base.$value[$key] : null`
fn image(value: &Value, key: &str, base: &str) -> Value {
    first_set(value, &[key]).map_or(Value::Null, |path| json!(format!("{base}{}", json::to_string(&path))))
}

/// `isExactTmdbTitle()`: the result's title equals the searched one, case aside.
fn is_exact_tmdb_title(result: &Value, title: &str, kind: &str) -> bool {
    let field = if kind == "movie" { "title" } else { "name" };
    let candidate = result
        .get(field)
        .filter(|value| !value.is_null())
        .map(json::to_string)
        .unwrap_or_default();
    let candidate = strings::trim(&candidate).to_lowercase();
    !candidate.is_empty() && candidate == strings::trim(title).to_lowercase()
}

/// `selectBestTmdbResult()`: an exact title first, then TMDB's popularity, then its order.
fn best_tmdb_result<'a>(results: &'a [Value], title: &str, kind: &str) -> &'a Value {
    let mut best: Option<(&Value, (bool, f64, i64))> = None;
    for (index, result) in results.iter().enumerate() {
        let score = (
            is_exact_tmdb_title(result, title, kind),
            result.get("popularity").map_or(0.0, json::float),
            -(index as i64),
        );
        let better = best
            .as_ref()
            .is_none_or(|(_, current)| score.partial_cmp(current) == Some(std::cmp::Ordering::Greater));
        if better {
            best = Some((result, score));
        }
    }
    best.map_or(&results[0], |(result, _)| result)
}

/// `enrichFromTvMaze()`
async fn enrich_from_tvmaze(recording: &Recording, timezone: &TimeZone) -> Result<bool, String> {
    let title = normalize_search_title(&recording.title);
    let Some(data) = cached_show(&format!("dvr.tvmaze.{}", hash::md5(&title)), fetch_tvmaze(&title)).await? else {
        return Ok(false);
    };
    let tvmaze_id = data.get("id").cloned();
    let mut metadata = metadata(recording);
    metadata.insert("tvmaze".into(), data);
    save_metadata(recording, metadata, timezone)
        .await
        .map_err(|error| error.to_string())?;
    ::tracing::debug!(title, tvmaze_id = ?tvmaze_id, "DVR metadata: TVMaze enrichment applied for recording {}", recording.id);
    Ok(true)
}

/// `fetchTvMaze()`: TVMaze's single search, whose 404 is a confirmed miss.
async fn fetch_tvmaze(title: &str) -> Result<Lookup, String> {
    let response = get(
        &format!("{TVMAZE_BASE_URL}/singlesearch/shows"),
        &[("q", title.to_string())],
    )
    .await?;
    if response.status == 404 {
        return Ok(Lookup::Miss);
    }
    if !response.successful() {
        return Ok(Lookup::Failed);
    }
    let show = response.json;
    if !json::truthy(&show) {
        return Ok(Lookup::Miss);
    }
    Ok(Lookup::Found(json!({
        "id": show.get("id").cloned().unwrap_or(Value::Null),
        "name": first_set(&show, &["name"]).unwrap_or_else(|| json!(title)),
        "overview": summary(&show, "summary"),
        "poster_url": artwork(&show, "image"),
        "premiered": first_set(&show, &["premiered"]),
        "genres": first_set(&show, &["genres"]).unwrap_or_else(|| json!([])),
        "network": show.get("network").and_then(|network| first_set(network, &["name"])),
    })))
}

/// `$value[$key] ? html_entity_decode(strip_tags($value[$key])) : null`
fn summary(value: &Value, key: &str) -> Value {
    match value.get(key) {
        Some(text) if json::truthy(text) => json!(html_entities::decode(&strings::strip_tags(&json::to_string(text)))),
        _ => Value::Null,
    }
}

/// `$value[$key]['original'] ?? $value[$key]['medium'] ?? null`
fn artwork(value: &Value, key: &str) -> Value {
    value
        .get(key)
        .and_then(|image| first_set(image, &["original", "medium"]))
        .unwrap_or(Value::Null)
}

/// An episode's lookup: a 404 or an empty body is a miss cached under `cache_key`, other
/// failures aren't cached.
async fn fetch_episode(cache_key: &str, url: &str, query: &[(&str, String)]) -> Result<Option<Value>, String> {
    let response = get(url, query).await?;
    if response.status == 404 {
        php_cache::put(cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
        return Ok(None);
    }
    if !response.successful() {
        return Ok(None);
    }
    if !json::truthy(&response.json) {
        php_cache::put(cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
        return Ok(None);
    }
    Ok(Some(response.json))
}

/// `fetchTmdbEpisode()`
async fn fetch_tmdb_episode(show_id: i64, season: i64, episode: i64, api_key: &str) -> Result<Option<Value>, String> {
    let cache_key = format!("dvr.tmdb.episode.{show_id}.{season}.{episode}");
    if let Some(data) = php_cache::get(&cache_key).await {
        return Ok(json::truthy(&data).then_some(data));
    }
    let url = format!("{TMDB_BASE_URL}/tv/{show_id}/season/{season}/episode/{episode}");
    let Some(found) = fetch_episode(&cache_key, &url, &[("api_key", api_key.to_string())]).await? else {
        return Ok(None);
    };
    let data = json!({
        "id": first_set(&found, &["id"]),
        "name": first_set(&found, &["name"]),
        "overview": first_set(&found, &["overview"]),
        "still_url": image(&found, "still_path", TMDB_STILL_BASE),
        "air_date": first_set(&found, &["air_date"]),
        "episode_number": first_set(&found, &["episode_number"]).unwrap_or_else(|| json!(episode)),
        "season_number": first_set(&found, &["season_number"]).unwrap_or_else(|| json!(season)),
    });
    php_cache::put(&cache_key, &data, CACHE_TTL_SECONDS).await;
    Ok(Some(data))
}

/// `fetchTvMazeEpisode()`
async fn fetch_tvmaze_episode(show_id: i64, season: i64, episode: i64) -> Result<Option<Value>, String> {
    let cache_key = format!("dvr.tvmaze.episode.{show_id}.{season}.{episode}");
    if let Some(data) = php_cache::get(&cache_key).await {
        return Ok(json::truthy(&data).then_some(data));
    }
    let url = format!("{TVMAZE_BASE_URL}/shows/{show_id}/episodebynumber");
    let query = [("season", season.to_string()), ("number", episode.to_string())];
    let Some(found) = fetch_episode(&cache_key, &url, &query).await? else {
        return Ok(None);
    };
    let data = json!({
        "id": first_set(&found, &["id"]),
        "name": first_set(&found, &["name"]),
        "summary": summary(&found, "summary"),
        "image": artwork(&found, "image"),
        "airdate": first_set(&found, &["airdate"]),
    });
    php_cache::put(&cache_key, &data, CACHE_TTL_SECONDS).await;
    Ok(Some(data))
}

// Pass 2.5

/// `resolveSeasonEpisodeFromAirDate()`: the season and episode of the one TMDB episode that
/// aired on the programme's date; none or several leave the numbers to the integration's
/// date-based fallback.
async fn resolve_season_episode_from_air_date(
    recording: &Recording,
    api_key: &str,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let metadata = metadata(recording);
    let Some(tmdb_id) = nested(&metadata, "tmdb", "id")
        .filter(|id| json::truthy(id))
        .map(json::int)
    else {
        return Ok(());
    };
    if nested(&metadata, "tmdb", "type").and_then(Value::as_str) != Some("tv") {
        return Ok(());
    }
    let Some(programme_start) = recording.programme_start else {
        return Ok(());
    };
    let air_date = programme_start
        .to_zoned_datetime(timezone.clone())
        .strftime("%Y-%m-%d")
        .to_string();

    let season_numbers = match fetch_tmdb_show_season_numbers(tmdb_id, api_key).await {
        Ok(Some(numbers)) => numbers,
        Ok(None) => return Ok(()),
        Err(error) => {
            ::tracing::debug!(
                "DVR metadata: air-date show fetch failed for recording {}: {error}",
                recording.id
            );
            return Ok(());
        }
    };

    let mut matches = Vec::new();
    for season_number in season_numbers {
        let episodes = match fetch_tmdb_season_episodes(tmdb_id, season_number, api_key).await {
            Ok(Some(Value::Array(episodes))) => episodes,
            Ok(_) => continue,
            Err(error) => {
                ::tracing::debug!(
                    "DVR metadata: air-date season fetch failed (S{season_number}) for recording {}: {error}",
                    recording.id
                );
                continue;
            }
        };
        for episode in episodes {
            if episode.get("air_date").and_then(Value::as_str) == Some(air_date.as_str()) {
                matches.push((season_number, episode.get("episode_number").map_or(0, json::int)));
            }
        }
    }

    if matches.len() != 1 {
        if matches.len() > 1 {
            ::tracing::debug!(
                tmdb_id,
                air_date,
                match_count = matches.len(),
                "DVR metadata: air-date matched multiple episodes for recording {} - falling through to MMDD",
                recording.id
            );
        }
        return Ok(());
    }
    let (season, episode) = matches[0];
    update(recording.id, numbers(Some(season), Some(episode)), timezone).await?;
    ::tracing::info!(
        recording_id = recording.id,
        tmdb_id,
        air_date,
        season,
        episode,
        "DVR metadata: resolved season/episode via air-date match for recording {}",
        recording.id
    );
    Ok(())
}

/// `fetchTmdbShowSeasonNumbers()`: the show's season numbers above 0. A show without seasons
/// is a cached miss; a failed request isn't cached.
async fn fetch_tmdb_show_season_numbers(tmdb_id: i64, api_key: &str) -> Result<Option<Vec<i64>>, String> {
    let cache_key = format!("dvr.tmdb.show.{tmdb_id}");
    let numbers = |data: &Value| -> Vec<i64> {
        match data {
            Value::Array(items) => items.iter().map(json::int).collect(),
            Value::Object(map) => map.values().map(json::int).collect(),
            _ => Vec::new(),
        }
    };
    if let Some(data) = php_cache::get(&cache_key).await {
        return Ok(json::truthy(&data).then(|| numbers(&data)));
    }
    let response = get(
        &format!("{TMDB_BASE_URL}/tv/{tmdb_id}"),
        &[("api_key", api_key.to_string())],
    )
    .await?;
    if !response.successful() {
        return Ok(None);
    }
    let seasons = response.json.get("seasons").cloned().unwrap_or(Value::Null);
    if !json::truthy(&response.json) || !json::truthy(&seasons) {
        php_cache::put(&cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
        return Ok(None);
    }
    let season_numbers: Vec<i64> = list(&seasons)
        .into_iter()
        .filter_map(|season| season.get("season_number").cloned())
        .filter(|number| json::is_numeric(number) && json::int(number) > 0)
        .map(|number| json::int(&number))
        .collect();
    php_cache::put(&cache_key, &json!(season_numbers), CACHE_TTL_SECONDS).await;
    Ok(Some(season_numbers))
}

/// `fetchTmdbSeasonEpisodes()`: a season's episodes; a 404 or a season without episodes is
/// a cached miss.
async fn fetch_tmdb_season_episodes(tmdb_id: i64, season_number: i64, api_key: &str) -> Result<Option<Value>, String> {
    let cache_key = format!("dvr.tmdb.season.{tmdb_id}.{season_number}");
    if let Some(data) = php_cache::get(&cache_key).await {
        return Ok(json::truthy(&data).then(|| Value::Array(list(&data))));
    }
    let url = format!("{TMDB_BASE_URL}/tv/{tmdb_id}/season/{season_number}");
    let response = get(&url, &[("api_key", api_key.to_string())]).await?;
    if response.status == 404 {
        php_cache::put(&cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
        return Ok(None);
    }
    if !response.successful() {
        return Ok(None);
    }
    let episodes = response.json.get("episodes").cloned().unwrap_or(Value::Null);
    if !json::truthy(&response.json) || !json::truthy(&episodes) {
        php_cache::put(&cache_key, &Value::Bool(false), CACHE_MISS_TTL_SECONDS).await;
        return Ok(None);
    }
    php_cache::put(&cache_key, &episodes, CACHE_TTL_SECONDS).await;
    Ok(Some(Value::Array(list(&episodes))))
}

/// A PHP array's values: a list, or an object's values in order.
fn list(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `resolveTmdbApiKey()`: the DVR setting's key, else the editor's, else `DVR_TMDB_API_KEY`.
async fn tmdb_api_key(setting: Option<&Setting>) -> laravel::Result<Option<String>> {
    if let Some(key) = setting
        .and_then(|setting| setting.tmdb_api_key.clone())
        .filter(|key| !strings::falsy(key))
    {
        return Ok(Some(key));
    }
    if let Some(key) = GeneralSettings::load()
        .await?
        .string("tmdb_api_key")
        .filter(|key| !strings::falsy(key))
    {
        return Ok(Some(key));
    }
    Ok(crate::config::editor()
        .dvr_tmdb_api_key
        .filter(|key| !strings::falsy(key)))
}

/// A response as the service reads it: the status and the decoded body.
struct Reply {
    status: u16,
    json: Value,
}

impl Reply {
    fn successful(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `$response->json('results', [])`
    fn results(&self) -> Vec<Value> {
        self.json.get("results").map(list).unwrap_or_default()
    }
}

/// `Http::timeout(10)->get($url, $query)`: an error when the request itself fails (PHP's
/// exception), else the reply whatever its status.
async fn get(url: &str, query: &[(&str, String)]) -> Result<Reply, String> {
    let query: Vec<String> = query
        .iter()
        .map(|(name, value)| format!("{name}={}", url::rawurlencode(value)))
        .collect();
    let url = if query.is_empty() {
        url.to_string()
    } else {
        format!("{url}?{}", query.join("&"))
    };
    let reply = |response: &client::Response| Reply {
        status: response.status().as_u16(),
        json: serde_json::from_slice(response.bytes())
            .map(json::decoded_as_array)
            .unwrap_or(Value::Null),
    };
    match client::get(&url).timeout(10.seconds()).send().await {
        Ok(response) => Ok(reply(&response)),
        Err(client::Error::Status(response)) => Ok(reply(&response)),
        Err(error) => Err(error.to_string()),
    }
}

/// A show lookup's failure, logged as the pass-level catch does.
fn pass_failed(recording: &Recording, source: &str, error: &str) {
    tracing::warn!(
        recording_id = recording.id,
        title = %recording.title,
        "DVR metadata: {source} enrichment failed for recording {}: {error}",
        recording.id
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_search_titles() {
        assert_eq!(normalize_search_title("Live  ᴸᶦᵛᵉ News 🔴 "), "Live News");
        assert_eq!(normalize_search_title("Pokémon"), "Pokémon");
    }

    #[test]
    fn strips_description_prefixes() {
        assert_eq!(
            strip_description_prefix("S01 E06 Landfall\nAfter a breakthrough.").as_deref(),
            Some("After a breakthrough.")
        );
        assert_eq!(strip_description_prefix("Episode 6: Landfall").as_deref(), None);
        assert_eq!(strip_description_prefix("Just a synopsis."), None);
    }

    #[test]
    fn picks_exact_titles_then_popularity() {
        let results = vec![
            json!({"name": "The Office (UK)", "popularity": 90.0}),
            json!({"name": "The Office", "popularity": 50.0}),
            json!({"name": "Office Space", "popularity": 99.0}),
        ];
        assert_eq!(best_tmdb_result(&results, "the office", "tv")["name"], "The Office");
        assert_eq!(best_tmdb_result(&results, "office", "tv")["name"], "Office Space");
    }
}
