//! An AIOStreams integration's Stremio meta (`AIOStreamsService::fetchMeta()`): from the
//! instance itself, else the public Stremio meta addons, then enriched with TMDB cast, logos,
//! seasons and recommendations. Catalog pages and stream lists are plain passthroughs the
//! Xtream actions request themselves (see `xtream::aiostreams`).

use laravel::http::client;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};

use crate::config::editor::editor;
use crate::media::on_demand;
use crate::media::tmdb::matching::{Tmdb, empty};
use crate::support::php_cache::{self, rate_limiter};
use crate::support::settings::GeneralSettings;
use crate::support::url::path_segment;
use crate::support::{json as php, network_guard, numbers, pcre::Pattern, strings};
use crate::xtream::features::Integration;

/// A week, the lifetime of every TMDB lookup cached here.
const WEEK_SECONDS: i64 = 7 * 86_400;

/// A request that never got an answer (PHP's uncaught `ConnectionException`).
#[derive(Debug)]
pub struct Unreachable;

/// An HTTP answer: its status and body decoded as PHP holds it.
pub struct Answer {
    pub status: u16,
    pub json: Value,
}

impl Answer {
    pub fn successful(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// [`get`] on an integration's own instance, held to its owner's network limits.
pub async fn get_owned(url: &str, seconds: i64, owner: Option<i64>) -> Result<Answer, Unreachable> {
    answer(network_guard::server_request(client::get(url), owner).await, seconds).await
}

/// `Http::timeout($seconds)->get($url)`.
async fn get(url: &str, seconds: i64) -> Result<Answer, Unreachable> {
    answer(client::get(url), seconds).await
}

async fn answer(request: client::PendingRequest, seconds: i64) -> Result<Answer, Unreachable> {
    let decode = |bytes: &[u8]| {
        serde_json::from_slice(bytes)
            .map(php::decoded_as_array)
            .unwrap_or(Value::Null)
    };
    match request.timeout(seconds.seconds()).send().await {
        Ok(response) => Ok(Answer {
            status: response.status().as_u16(),
            json: decode(response.bytes()),
        }),
        Err(client::Error::Status(response)) => Ok(Answer {
            status: response.status().as_u16(),
            json: decode(response.bytes()),
        }),
        Err(error) => {
            tracing::error!("AIOStreams request error: {error}");
            Err(Unreachable)
        }
    }
}

/// `Cache::remember($key, $seconds, $callback)` for a value the callback may not find (a null
/// is stored, and read back as a miss).
async fn remember<F>(key: &str, seconds: i64, callback: F) -> Value
where
    F: std::future::Future<Output = Option<Value>>,
{
    if let Some(cached) = php_cache::get(key).await.filter(|cached| !cached.is_null()) {
        return cached;
    }
    let value = callback.await.unwrap_or(Value::Null);
    php_cache::put(key, &value, seconds).await;
    value
}

/// `array_filter($values, fn ($value) => $value !== null && $value !== [] && $value !== '')`.
fn filled_only(values: Vec<(&str, Value)>) -> Map<String, Value> {
    values
        .into_iter()
        .filter(|(_, value)| match value {
            Value::Null => false,
            Value::Array(items) => !items.is_empty(),
            Value::Object(map) => !map.is_empty(),
            Value::String(text) => !text.is_empty(),
            _ => true,
        })
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `preg_match($pattern, $subject, $matches)`'s first group.
fn group(pattern: &str, subject: &str) -> Option<String> {
    Pattern::compile(pattern).ok()?.first_group(subject)
}

fn is_match(pattern: &str, subject: &str) -> bool {
    Pattern::compile(pattern).is_ok_and(|pattern| pattern.is_match(subject))
}

/// A PHP float as `json_encode()` writes it (a whole one without its fraction).
fn php_float(value: f64) -> Value {
    php::decoded_as_array(json!(value))
}

/// A PHP list's or array's values.
fn values_of(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

pub struct AioStreams<'a> {
    integration: &'a Integration,
    base_url: String,
    rate_limit: i64,
    tmdb: Option<Tmdb>,
    now: Timestamp,
}

impl<'a> AioStreams<'a> {
    pub fn new(integration: &'a Integration, settings: &GeneralSettings, now: Timestamp) -> Self {
        Self {
            integration,
            base_url: integration.manifest_base_url().unwrap_or_default(),
            rate_limit: settings
                .value("aiostreams_rate_limit")
                .filter(|limit| !limit.is_null())
                .map_or(20, php::int),
            tmdb: on_demand::tmdb_config(settings).map(|config| Tmdb::new(config, 70)),
            now,
        }
    }

    fn tmdb_enrich(&self) -> bool {
        self.integration.aiostreams_tmdb_enrich.unwrap_or(true)
    }

    /// `waitForRateLimit()`.
    async fn wait_for_rate_limit(&self) {
        let key = format!("aiostreams-rate-limit-{}", self.integration.id);
        if rate_limiter::too_many_attempts(&key, self.rate_limit).await {
            let seconds = rate_limiter::available_in(&key, self.now).await;
            if seconds > 0 {
                laravel::task::sleep(std::time::Duration::from_secs(seconds as u64)).await;
            }
        }
        rate_limiter::hit(&key, 60, self.now).await;
    }

    /// `fetchCatalog()`: a catalog page (its `skip` offset and extras such as `search`), or
    /// `None` when the request failed (PHP's `MediaServerException`).
    pub async fn fetch_catalog(
        &self,
        kind: &str,
        catalog_id: &str,
        skip: i64,
        extra: &[(&str, &str)],
    ) -> Option<Value> {
        let mut parts = Vec::new();
        if skip > 0 {
            parts.push(format!("skip={skip}"));
        }
        for (key, value) in extra {
            parts.push(format!("{key}={}", crate::support::url::rawurlencode(value)));
        }
        let mut path = format!("catalog/{}/{}", path_segment(kind), path_segment(catalog_id));
        if !parts.is_empty() {
            path.push('/');
            path.push_str(&parts.join("&"));
        }
        self.wait_for_rate_limit().await;
        // `retry(2, 1000)`: a second try a second later
        for attempt in 0..2 {
            if attempt > 0 {
                laravel::task::sleep(std::time::Duration::from_secs(1)).await;
            }
            if let Ok(answer) = get_owned(&format!("{}/{path}.json", self.base_url), 20, self.integration.user_id).await
                && answer.successful()
            {
                return Some(if answer.json.is_null() { json!({}) } else { answer.json });
            }
        }
        None
    }

    /// `fetchStreams()`: the streams the instance offers for an item, or `None` when the
    /// request failed (PHP's `MediaServerException`, which every caller treats as no streams).
    /// Deliberately no retry: the callers' own retries surface failures.
    pub async fn fetch_streams(&self, kind: &str, id: &str) -> Option<Value> {
        self.wait_for_rate_limit().await;
        let answer = get_owned(
            &format!(
                "{}/stream/{}/{}.json",
                self.base_url,
                path_segment(kind),
                path_segment(id)
            ),
            30,
            self.integration.user_id,
        )
        .await
        .ok()?;
        if !answer.successful() {
            tracing::warn!("AIOStreams stream fetch failed: HTTP {}", answer.status);
            return None;
        }
        Some(if answer.json.is_null() { json!({}) } else { answer.json })
    }

    /// `fetchMeta()`.
    pub async fn fetch_meta(&self, kind: &str, id: &str) -> Result<Option<Value>, Unreachable> {
        if let Some(data) = self.fetch_meta_raw(kind, id).await? {
            return Ok(Some(self.enrich_meta_with_tmdb(data, kind, id).await));
        }
        if id.starts_with("tmdb:") && self.tmdb_enrich() {
            return self.fetch_meta_from_tmdb_direct(kind, id).await;
        }
        Ok(None)
    }

    /// `fetchMetaFromTmdbDirect()`.
    async fn fetch_meta_from_tmdb_direct(&self, kind: &str, id: &str) -> Result<Option<Value>, Unreachable> {
        let Some(tmdb_id) = group("/^tmdb:(\\d+)/", id) else {
            return Ok(None);
        };
        let Some(tmdb) = self.tmdb.as_ref() else {
            return Ok(None);
        };
        let tmdb_id = numbers::int(&tmdb_id);
        let is_series = kind == "series";
        let details = self.details(tmdb, kind, tmdb_id).await;
        if !details.is_object() {
            return Ok(None);
        }
        let field = |key: &str| details.get(key).cloned().unwrap_or(Value::Null);
        let release_date = details
            .get("first_air_date")
            .filter(|date| !date.is_null())
            .or_else(|| details.get("release_date"))
            .cloned()
            .unwrap_or(Value::Null);
        let genres: Vec<Value> = match details.get("genres") {
            Some(Value::String(genres)) => genres
                .split(',')
                .map(strings::trim)
                .filter(|genre| !strings::falsy(genre))
                .map(|genre| json!(genre))
                .collect(),
            _ => Vec::new(),
        };
        let name = details
            .get("name")
            .filter(|name| !name.is_null())
            .or_else(|| details.get("title").filter(|title| !title.is_null()))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let year = if php::truthy(&release_date) {
            let text = php::to_string(&release_date);
            json!(String::from_utf8_lossy(&text.as_bytes()[..text.len().min(4)]))
        } else {
            Value::Null
        };
        let rating = match details.get("vote_average") {
            Some(value) if !value.is_null() => json!(numbers::float_to_string(numbers::round(php::float(value), 1))),
            _ => Value::Null,
        };
        let mut meta = filled_only(vec![
            ("id", json!(id)),
            ("type", json!(kind)),
            ("name", name),
            ("poster", field("poster_url")),
            ("background", field("backdrop_url")),
            ("description", field("overview")),
            ("year", year),
            ("imdbRating", rating),
            ("genres", Value::Array(genres)),
            ("clearlogo", field("logo_url")),
            ("director", field("director")),
            ("runtime", field("runtime")),
            ("cast_list", field("cast_list")),
            ("imdb_id", field("imdb_id")),
        ]);

        if is_series {
            let seasons = self.tmdb_seasons(tmdb, tmdb_id, &details).await;
            let shaped = shape_tmdb_seasons(&seasons);
            if !shaped.is_empty() {
                meta.insert("seasons".into(), Value::Array(shaped));
            }
            let imdb_meta = match meta.get("imdb_id").filter(|imdb| !empty(Some(imdb))) {
                Some(imdb_id) => self
                    .fetch_meta_raw(kind, &php::to_string(imdb_id))
                    .await?
                    .and_then(|raw| raw.get("meta").cloned()),
                None => None,
            };
            let imdb_meta = imdb_meta.unwrap_or(Value::Null);
            if let Some(Value::Array(videos)) = imdb_meta.get("videos")
                && !videos.is_empty()
            {
                meta.insert(
                    "videos".into(),
                    Value::Array(apply_tmdb_episode_stats(videos, &seasons)),
                );
            }
            if !empty(imdb_meta.get("runtime")) {
                meta.insert("runtime".into(), imdb_meta["runtime"].clone());
            }
        }

        if !empty(details.get("recommendations")) {
            meta.insert(
                "related".into(),
                shape_tmdb_recommendations(details.get("recommendations")),
            );
        }
        Ok(Some(json!({ "meta": meta })))
    }

    /// `fetchMetaRaw()`.
    async fn fetch_meta_raw(&self, kind: &str, id: &str) -> Result<Option<Value>, Unreachable> {
        if !self.manifest_supports_meta_for(id) {
            return self.fetch_meta_from_stremio_addon(kind, id).await;
        }
        self.wait_for_rate_limit().await;
        let answer = get_owned(
            &format!(
                "{}/meta/{}/{}.json",
                self.base_url,
                path_segment(kind),
                path_segment(id)
            ),
            15,
            self.integration.user_id,
        )
        .await?;
        if answer.successful() && answer.json.is_object() && !empty(answer.json.get("meta")) {
            return Ok(Some(answer.json));
        }
        if let Some(fallback) = self.fetch_meta_from_stremio_addon(kind, id).await? {
            return Ok(Some(fallback));
        }
        tracing::warn!("AIOStreams meta fetch failed for {kind}/{id}: HTTP {}", answer.status);
        Ok(None)
    }

    /// `manifestSupportsMetaFor()`.
    fn manifest_supports_meta_for(&self, id: &str) -> bool {
        let Some(prefixes) = self
            .integration
            .aiostreams_meta_id_prefixes
            .as_ref()
            .filter(|prefixes| !prefixes.is_null())
        else {
            return true;
        };
        let prefixes = values_of(Some(prefixes));
        prefixes.iter().any(|prefix| match prefix {
            Value::String(prefix) => prefix == "*" || (!prefix.is_empty() && id.starts_with(prefix.as_str())),
            _ => false,
        })
    }

    /// `fetchMetaFromStremioAddon()`.
    async fn fetch_meta_from_stremio_addon(&self, kind: &str, id: &str) -> Result<Option<Value>, Unreachable> {
        let config = editor();
        let base = if id.starts_with("tt") {
            config
                .stremio_cinemeta_url
                .unwrap_or_else(|| "https://v3-cinemeta.strem.io".into())
        } else if id.starts_with("kitsu:") {
            config
                .stremio_kitsu_url
                .unwrap_or_else(|| "https://anime-kitsu.strem.fun".into())
        } else if id.starts_with("tmdb:") {
            config.stremio_tmdb_addon_url.unwrap_or_default()
        } else {
            String::new()
        };
        if base.is_empty() {
            return Ok(None);
        }
        let url = format!(
            "{}/meta/{}/{}.json",
            base.trim_end_matches('/'),
            path_segment(kind),
            path_segment(id)
        );
        let answer = get(&url, 15).await?;
        if !answer.successful() {
            return Ok(None);
        }
        Ok((answer.json.is_object() && !empty(answer.json.get("meta"))).then_some(answer.json))
    }

    /// The cached `getMovieDetails()`/`getTvSeriesDetails()` payload.
    async fn details(&self, tmdb: &Tmdb, kind: &str, tmdb_id: i64) -> Value {
        remember(
            &format!("aiostreams.tmdb.details.{kind}.{tmdb_id}"),
            WEEK_SECONDS,
            async {
                if kind == "series" {
                    tmdb.tv_details(tmdb_id).await
                } else {
                    tmdb.movie_details(tmdb_id).await
                }
            },
        )
        .await
    }

    /// `enrichMetaWithTmdb()`.
    pub async fn enrich_meta_with_tmdb(&self, mut data: Value, kind: &str, id: &str) -> Value {
        if !self.tmdb_enrich() {
            return data;
        }
        let Some(mut meta) = data
            .get("meta")
            .filter(|meta| meta.is_object() || meta.is_array())
            .cloned()
        else {
            return data;
        };
        let Some(tmdb) = self.tmdb.as_ref() else {
            return data;
        };
        let meta_map = meta.as_object().cloned().unwrap_or_default();
        let (imdb, mut tmdb_id) = extract_movie_db_ids(id, &meta_map);
        if tmdb_id.is_none()
            && let Some(imdb) = imdb.filter(|imdb| !strings::falsy(imdb))
        {
            let hint = if kind == "series" { "tv" } else { "movie" };
            let found = remember(&format!("aiostreams.tmdb.imdbmap.{hint}.{imdb}"), WEEK_SECONDS, async {
                tmdb.find_by_external_id(&imdb, "imdb_id").await
            })
            .await;
            tmdb_id = found.get("tmdb_id").filter(|id| php::truthy(id)).map(matching_int);
        }
        let Some(tmdb_id) = tmdb_id.filter(|id| *id != 0) else {
            return data;
        };
        let is_series = kind == "series";
        let details = self.details(tmdb, kind, tmdb_id).await;
        if !details.is_object() {
            return data;
        }
        // A list-shaped meta (PHP array) takes string keys as an object would.
        if !meta.is_object() {
            meta = Value::Object(
                values_of(Some(&meta))
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| (index.to_string(), value))
                    .collect(),
            );
        }
        let fill = |meta: &mut Value, key: &str, from: &str| {
            if !empty(details.get(from)) && empty(meta.get(key)) {
                meta[key] = details[from].clone();
            }
        };
        fill(&mut meta, "cast_list", "cast_list");
        fill(&mut meta, "clearlogo", "logo_url");
        fill(&mut meta, "background", "backdrop_url");

        if is_series {
            let seasons = self.tmdb_seasons(tmdb, tmdb_id, &details).await;
            let shaped = shape_tmdb_seasons(&seasons);
            if !shaped.is_empty() {
                meta["seasons"] = Value::Array(shaped);
            }
            if let Some(videos) = meta
                .get("videos")
                .filter(|videos| videos.is_array() || videos.is_object())
            {
                let videos = values_of(Some(videos));
                meta["videos"] = Value::Array(apply_tmdb_episode_stats(&videos, &seasons));
            }
        }

        if !empty(details.get("recommendations")) && empty(meta.get("related")) {
            meta["related"] = shape_tmdb_recommendations(details.get("recommendations"));
        }
        data["meta"] = meta;
        data
    }

    /// `fetchTmdbSeasons()`.
    async fn tmdb_seasons(&self, tmdb: &Tmdb, tmdb_id: i64, details: &Value) -> Vec<Value> {
        let count = details.get("number_of_seasons").map_or(0, matching_int);
        let mut numbers: Vec<i64> = (1..=count.max(1)).collect();
        numbers.push(0);
        let seasons = remember(
            &format!("aiostreams.tmdb.seasons.episodes.{tmdb_id}"),
            WEEK_SECONDS,
            async { Some(Value::Array(tmdb.all_seasons(tmdb_id, &numbers).await)) },
        )
        .await;
        match seasons {
            Value::Array(_) | Value::Object(_) => values_of(Some(&seasons)),
            _ => Vec::new(),
        }
    }
}

/// PHP's `(int)` of a decoded value.
fn matching_int(value: &Value) -> i64 {
    crate::media::tmdb::matching::int_cast(value)
}

/// `applyTmdbEpisodeStats()`.
fn apply_tmdb_episode_stats(videos: &[Value], seasons: &[Value]) -> Vec<Value> {
    let mut by_id: Vec<(i64, Map<String, Value>)> = Vec::new();
    let mut by_number: Vec<(String, Map<String, Value>)> = Vec::new();
    for season in seasons {
        for episode in values_of(season.get("episodes")) {
            let mut stats = Map::new();
            if !empty(episode.get("runtime")) {
                stats.insert("runtime".into(), json!(matching_int(&episode["runtime"])));
            }
            if !empty(episode.get("vote_average")) {
                stats.insert(
                    "rating".into(),
                    php_float(numbers::round(php::float(&episode["vote_average"]), 1)),
                );
            }
            if stats.is_empty() {
                continue;
            }
            if let Some(id) = episode.get("id").filter(|id| !id.is_null()) {
                let id = matching_int(id);
                match by_id.iter_mut().find(|(existing, _)| *existing == id) {
                    Some((_, existing)) => *existing = stats.clone(),
                    None => by_id.push((id, stats.clone())),
                }
            }
            let (season_number, episode_number) = (episode.get("season_number"), episode.get("episode_number"));
            if let (Some(season_number), Some(episode_number)) = (
                season_number.filter(|number| !number.is_null()),
                episode_number.filter(|number| !number.is_null()),
            ) {
                let key = format!("{}:{}", matching_int(season_number), matching_int(episode_number));
                match by_number.iter_mut().find(|(existing, _)| *existing == key) {
                    Some((_, existing)) => *existing = stats,
                    None => by_number.push((key, stats)),
                }
            }
        }
    }
    if by_id.is_empty() && by_number.is_empty() {
        return videos.to_vec();
    }
    videos
        .iter()
        .map(|video| {
            let Value::Object(map) = video else {
                return video.clone();
            };
            let stats = match map.get("moviedb_id").filter(|id| !id.is_null()) {
                Some(id) => {
                    let id = matching_int(id);
                    by_id
                        .iter()
                        .find(|(existing, _)| *existing == id)
                        .map(|(_, stats)| stats)
                }
                None => {
                    let number = |key: &str| map.get(key).filter(|value| !value.is_null()).map_or(0, matching_int);
                    let key = format!("{}:{}", number("season"), number("episode"));
                    by_number
                        .iter()
                        .find(|(existing, _)| *existing == key)
                        .map(|(_, stats)| stats)
                }
            };
            match stats {
                Some(stats) => {
                    let mut merged = map.clone();
                    for (key, value) in stats {
                        merged.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                    Value::Object(merged)
                }
                None => video.clone(),
            }
        })
        .collect()
}

/// `shapeTmdbSeasons()`.
fn shape_tmdb_seasons(seasons: &[Value]) -> Vec<Value> {
    seasons
        .iter()
        .filter(|season| season.is_object() && season.get("season_number").is_some_and(|number| !number.is_null()))
        .map(|season| {
            let field = |key: &str| season.get(key).cloned().unwrap_or(Value::Null);
            let poster = season
                .get("poster_path")
                .filter(|path| !empty(Some(path)))
                .map_or(Value::Null, |path| {
                    json!(format!("https://image.tmdb.org/t/p/w500{}", php::to_string(path)))
                });
            let episode_count = match season.get("episode_count") {
                Some(count) if !count.is_null() => json!(matching_int(count)),
                _ => Value::Null,
            };
            Value::Object(filled_only_strings(vec![
                ("season_number", json!(matching_int(&season["season_number"]))),
                ("name", field("name")),
                ("episode_count", episode_count),
                ("overview", field("overview")),
                ("air_date", field("air_date")),
                ("cover_big", poster),
            ]))
        })
        .collect()
}

/// `array_filter($values, fn ($value) => $value !== null && $value !== '')`.
fn filled_only_strings(values: Vec<(&str, Value)>) -> Map<String, Value> {
    values
        .into_iter()
        .filter(|(_, value)| !value.is_null() && value.as_str() != Some(""))
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `shapeTmdbRecommendations()`.
fn shape_tmdb_recommendations(recommendations: Option<&Value>) -> Value {
    Value::Array(
        values_of(recommendations)
            .into_iter()
            .filter(|recommendation| !empty(recommendation.get("tmdb_id")))
            .map(|recommendation| {
                let kind = if recommendation.get("media_type").and_then(Value::as_str) == Some("tv") {
                    "series"
                } else {
                    "movie"
                };
                Value::Object(filled_only_strings(vec![
                    (
                        "id",
                        json!(format!("tmdb:{}", php::to_string(&recommendation["tmdb_id"]))),
                    ),
                    ("type", json!(kind)),
                    (
                        "name",
                        recommendation
                            .get("title")
                            .filter(|title| !title.is_null())
                            .cloned()
                            .unwrap_or_else(|| json!("")),
                    ),
                    (
                        "poster",
                        recommendation.get("poster_url").cloned().unwrap_or(Value::Null),
                    ),
                ]))
            })
            .collect(),
    )
}

/// `extractMovieDbIds()`: the item's IMDb and TMDB ids, from its id and the meta's own
/// cross-references.
pub fn extract_movie_db_ids(item_id: &str, meta: &Map<String, Value>) -> (Option<String>, Option<i64>) {
    let mut imdb = group("/^(tt\\d+)/", item_id);
    let mut tmdb = if imdb.is_none() {
        group("/^tmdb:(\\d+)/", item_id).map(|id| numbers::int(&id))
    } else {
        None
    };
    if imdb.is_none() {
        imdb = meta.get("imdb_id").and_then(Value::as_str).map(str::to_owned);
    }
    if tmdb.is_none() {
        let cross = meta
            .get("moviedb_id")
            .filter(|id| !id.is_null())
            .or_else(|| meta.get("tmdb_id"))
            .filter(|id| php::is_numeric(id));
        tmdb = cross.map(matching_int);
    }
    if (imdb.as_deref().is_none_or(strings::falsy) || tmdb.is_none_or(|id| id == 0))
        && !empty(meta.get("links"))
        && meta
            .get("links")
            .is_some_and(|links| links.is_array() || links.is_object())
    {
        for link in values_of(meta.get("links")) {
            if !link.is_object() {
                continue;
            }
            let category = link
                .get("category")
                .map(php::to_string)
                .unwrap_or_default()
                .to_lowercase();
            if imdb.as_deref().is_none_or(strings::falsy) && category == "imdb" {
                match link.get("name") {
                    Some(Value::String(name)) if is_match("/^tt\\d+$/", name) => {
                        imdb = Some(name.clone());
                    }
                    _ => {
                        if let Some(Value::String(url)) = link.get("url")
                            && let Some(found) = group("/(tt\\d+)/", url)
                        {
                            imdb = Some(found);
                        }
                    }
                }
            }
            if tmdb.is_none_or(|id| id == 0) && (category == "tmdb" || category == "moviedb") {
                match link.get("name") {
                    Some(name) if php::is_numeric(name) => tmdb = Some(matching_int(name)),
                    _ => {
                        if let Some(Value::String(url)) = link.get("url")
                            && let Some(found) = group("/(\\d+)/", url)
                        {
                            tmdb = Some(numbers::int(&found));
                        }
                    }
                }
            }
        }
    }
    (imdb, tmdb)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The enrichment shapers against PHP's own output for the same input (recorded
    /// before the port).
    #[test]
    fn shapes_tmdb_enrichment_as_php_does() {
        let input: Value = serde_json::from_str(include_str!("testdata/aiostreams_input.json")).unwrap();
        let expected: Value = serde_json::from_str(include_str!("testdata/aiostreams_expected.json")).unwrap();
        let seasons = values_of(input.get("seasons"));
        let videos = values_of(input.get("videos"));
        assert_eq!(
            Value::Array(apply_tmdb_episode_stats(&videos, &seasons)),
            expected["stats"]
        );
        assert_eq!(Value::Array(shape_tmdb_seasons(&seasons)), expected["seasons"]);
        assert_eq!(
            shape_tmdb_recommendations(input.get("recommendations")),
            expected["related"]
        );
        let ids: Vec<Value> = values_of(input.get("ids"))
            .iter()
            .map(|case| {
                let meta = case[1].as_object().cloned().unwrap_or_default();
                let (imdb, tmdb) = extract_movie_db_ids(case[0].as_str().unwrap(), &meta);
                json!({ "imdb": imdb, "tmdb": tmdb })
            })
            .collect();
        assert_eq!(Value::Array(ids), expected["ids"]);
    }
}
