//! `TmdbService`'s search, matching and details lookups as `FetchTmdbIds` uses them: title
//! normalization, `findBestMatch()` with PHP's `similar_text()`/`levenshtein()` scoring,
//! alternative titles, external ids, movie/TV details and season details.
//!
//! Requests go through the shared TMDB rate limit (one slot per request). Responses PHP caches
//! across jobs (alternative titles, season details) are kept for the run only.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Map, Value, json};

use crate::media::tmdb::client::{Config, wait_for_rate_limit};
use crate::support::{json, numbers, pcre::Pattern, strings};

const BASE_URL: &str = "https://api.themoviedb.org/3";

/// `MIN_YEAR_ONLY_MATCH_SIMILARITY`
const MIN_YEAR_ONLY_MATCH_SIMILARITY: f64 = 35.0;

/// A TMDB response: its status and decoded body (`null` when it isn't JSON).
pub struct Reply {
    pub status: u16,
    pub json: Value,
}

impl Reply {
    pub(super) fn successful(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub struct Tmdb {
    config: Config,
    confidence_threshold: i64,
    /// Answers PHP keeps in its cache (alternative titles, season details), for this run.
    memo: Mutex<HashMap<String, Value>>,
}

/// `rawurlencode()`, as Guzzle builds the query (RFC 3986).
fn rawurlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `urlencode()`: spaces as `+`.
fn urlencode(value: &str) -> String {
    rawurlencode(value).replace("%20", "+")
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

/// PHP's `empty()`.
pub fn empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(bool)) => !bool,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::String(string)) => strings::falsy(string),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
    }
}

/// PHP's `(int)` of a decoded value.
pub fn int_cast(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(string) => numbers::int(string),
        Value::Bool(bool) => i64::from(*bool),
        Value::Array(items) => i64::from(!items.is_empty()),
        Value::Object(map) => i64::from(!map.is_empty()),
        Value::Null => 0,
    }
}

/// A PHP list's or array's values.
fn items(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `substr($date, 0, 4)` then `(int)`.
fn year_of(date: &Value) -> Option<i64> {
    let text = json::to_string(date);
    if strings::falsy(&text) {
        return None;
    }
    let prefix = String::from_utf8_lossy(&text.as_bytes()[..text.len().min(4)]).into_owned();
    Some(numbers::int(&prefix))
}

impl Tmdb {
    pub fn new(config: Config, confidence_threshold: i64) -> Self {
        Self {
            config,
            confidence_threshold,
            memo: Mutex::new(HashMap::new()),
        }
    }

    pub fn language(&self) -> &str {
        &self.config.language
    }

    /// `Http::timeout(15)->get(BASE_URL.$path, $query)` behind the shared rate limit; none
    /// when the request itself fails (PHP's catch).
    pub async fn request(&self, path: &str, query: &[(&str, String)]) -> Option<Reply> {
        let query: Vec<String> = query
            .iter()
            .map(|(name, value)| format!("{name}={}", rawurlencode(value)))
            .collect();
        let base = self.config.base_url.as_deref().unwrap_or(BASE_URL);
        let url = if query.is_empty() {
            format!("{base}{path}")
        } else {
            format!("{base}{path}?{}", query.join("&"))
        };
        wait_for_rate_limit(self.config.rate_limit).await;
        match client::get(&url).timeout(15.seconds()).send().await {
            // `$response->json()`: decoded into PHP arrays
            Ok(response) => Some(Reply {
                status: response.status().as_u16(),
                json: serde_json::from_slice(response.bytes())
                    .map(json::decoded_as_array)
                    .unwrap_or(Value::Null),
            }),
            Err(client::Error::Status(response)) => Some(Reply {
                status: response.status().as_u16(),
                json: serde_json::from_slice(response.bytes())
                    .map(json::decoded_as_array)
                    .unwrap_or(Value::Null),
            }),
            Err(error) => {
                tracing::error!("TMDB request error: {error}");
                None
            }
        }
    }

    pub(super) fn key(&self) -> (&'static str, String) {
        ("api_key", self.config.api_key.clone())
    }

    /// `searchMovie()`, with the language it's searched in (PHP swaps `$this->language`).
    pub async fn search_movie(
        &self,
        title: &str,
        year: Option<i64>,
        try_fallback: bool,
        skip_year_extraction: bool,
        language: &str,
    ) -> Option<Value> {
        let year = if year.is_none() && !skip_year_extraction {
            extract_year_from_title(title)
        } else {
            year
        };
        let normalized = normalize_title(title);
        let mut query = vec![
            self.key(),
            ("query", normalized.clone()),
            ("language", language.to_string()),
            ("include_adult", "0".into()),
        ];
        if let Some(year) = year.filter(|year| *year != 0) {
            query.push(("year", year.to_string()));
        }
        let reply = self.request("/search/movie", &query).await?;
        if !reply.successful() {
            tracing::warn!(title, status = reply.status, "TMDB movie search failed");
            return None;
        }
        let results = items(get(&reply.json, "results"));
        if results.is_empty() {
            if year.is_some_and(|year| year != 0) {
                return Box::pin(self.search_movie(title, None, try_fallback, true, language)).await;
            }
            if try_fallback && normalized.contains(" - ") {
                let main = php_trim(normalized.split(" - ").next().unwrap_or(""));
                return self
                    .search_movie_simple(main, extract_year_from_title(title), language)
                    .await;
            }
            if try_fallback && language != "en-US" {
                return Box::pin(self.search_movie(title, extract_year_from_title(title), false, false, "en-US")).await;
            }
            return None;
        }

        if let Some(found) = self
            .find_best_match(&results, title, year, "title", "release_date", "movie")
            .await
        {
            let external = self
                .external_ids(
                    "movie",
                    found.get("id").filter(|id| !id.is_null()).map(int_cast).unwrap_or(0),
                )
                .await;
            return Some(json!({
                "tmdb_id": found.get("id").cloned().unwrap_or(Value::Null),
                "imdb_id": get(&external, "imdb_id").cloned().unwrap_or(Value::Null),
                "title": found.get("title").cloned().unwrap_or(Value::Null),
                "original_title": found.get("original_title").cloned().unwrap_or(Value::Null),
                "release_date": found.get("release_date").cloned().unwrap_or(Value::Null),
                "confidence": found.get("_confidence").cloned().unwrap_or(json!(0)),
            }));
        }

        if try_fallback {
            for separator in [" - ", ": "] {
                if normalized.contains(separator) {
                    let main = php_trim(normalized.split(separator).next().unwrap_or(""));
                    if let Some(found) = self.search_movie_simple(main, year, language).await {
                        return Some(found);
                    }
                }
            }
            if let Some(year) = year.filter(|year| *year != 0) {
                let normalized_for_fallback = normalize_for_comparison(&normalized);
                for result in &results {
                    let result_year = get(result, "release_date")
                        .and_then(year_of)
                        .or_else(|| result.get("release_date").map(|_| 0));
                    if result_year != Some(year) {
                        continue;
                    }
                    let similarity = calculate_similarity(
                        &normalized_for_fallback,
                        &normalize_for_comparison(&get(result, "title").map(json::to_string).unwrap_or_default()),
                    );
                    if similarity < MIN_YEAR_ONLY_MATCH_SIMILARITY {
                        continue;
                    }
                    let external = self
                        .external_ids("movie", get(result, "id").map(int_cast).unwrap_or(0))
                        .await;
                    return Some(json!({
                        "tmdb_id": result.get("id").cloned().unwrap_or(Value::Null),
                        "imdb_id": get(&external, "imdb_id").cloned().unwrap_or(Value::Null),
                        "title": result.get("title").cloned().unwrap_or(Value::Null),
                        "release_date": result.get("release_date").cloned().unwrap_or(Value::Null),
                        "confidence": 50,
                    }));
                }
            }
            let fallback_language = if language == "en-US" { "de-DE" } else { "en-US" };
            return Box::pin(self.search_movie(title, year, false, false, fallback_language)).await;
        }
        None
    }

    /// `searchMovieSimple()`
    async fn search_movie_simple(&self, title: &str, year: Option<i64>, language: &str) -> Option<Value> {
        let mut query = vec![
            self.key(),
            ("query", title.to_string()),
            ("language", language.to_string()),
            ("include_adult", "0".into()),
        ];
        let has_year = year.is_some_and(|year| year != 0);
        if let Some(year) = year.filter(|year| *year != 0) {
            query.push(("year", year.to_string()));
        }
        let reply = self.request("/search/movie", &query).await?;
        if !reply.successful() {
            return None;
        }
        let mut results = items(get(&reply.json, "results"));
        if results.is_empty() && has_year {
            query.retain(|(name, _)| *name != "year");
            results = self
                .request("/search/movie", &query)
                .await
                .map(|reply| items(get(&reply.json, "results")))
                .unwrap_or_default();
        }
        let mut found = results.first()?.clone();
        if let Some(year) = year.filter(|year| *year != 0) {
            for result in &results {
                let result_year = result.get("release_date").map(|date| year_of(date).unwrap_or(0));
                if result_year == Some(year) {
                    found = result.clone();
                    break;
                }
            }
        }
        let external = self
            .external_ids(
                "movie",
                found.get("id").filter(|id| !id.is_null()).map(int_cast).unwrap_or(0),
            )
            .await;
        Some(json!({
            "tmdb_id": found.get("id").cloned().unwrap_or(Value::Null),
            "imdb_id": get(&external, "imdb_id").cloned().unwrap_or(Value::Null),
            "title": found.get("title").cloned().unwrap_or(Value::Null),
            "original_title": found.get("original_title").cloned().unwrap_or(Value::Null),
            "release_date": found.get("release_date").cloned().unwrap_or(Value::Null),
            "confidence": 60,
        }))
    }

    /// `searchTvSeries()`
    pub async fn search_tv_series(&self, name: &str, year: Option<i64>) -> Option<Value> {
        let normalized = normalize_title(name);
        let mut languages = vec![self.config.language.clone()];
        if self.config.language != "en-US" {
            languages.push("en-US".into());
        }
        for language in &languages {
            let mut query = vec![
                self.key(),
                ("query", normalized.clone()),
                ("language", language.clone()),
                ("include_adult", "0".into()),
            ];
            if let Some(year) = year.filter(|year| *year != 0) {
                query.push(("first_air_date_year", year.to_string()));
            }
            let Some(reply) = self.request("/search/tv", &query).await else {
                // A request exception ends the search (PHP's outer catch)
                return None;
            };
            if !reply.successful() {
                tracing::warn!(name, status = reply.status, "TMDB TV search failed");
                continue;
            }
            let results = items(get(&reply.json, "results"));
            if !results.is_empty()
                && let Some(found) = self
                    .find_best_match(&results, name, year, "name", "first_air_date", "tv")
                    .await
            {
                let external = self
                    .external_ids(
                        "tv",
                        found.get("id").filter(|id| !id.is_null()).map(int_cast).unwrap_or(0),
                    )
                    .await;
                return Some(json!({
                    "tmdb_id": found.get("id").cloned().unwrap_or(Value::Null),
                    "tvdb_id": get(&external, "tvdb_id").cloned().unwrap_or(Value::Null),
                    "imdb_id": get(&external, "imdb_id").cloned().unwrap_or(Value::Null),
                    "name": found.get("name").cloned().unwrap_or(Value::Null),
                    "original_name": found.get("original_name").cloned().unwrap_or(Value::Null),
                    "first_air_date": found.get("first_air_date").cloned().unwrap_or(Value::Null),
                    "confidence": found.get("_confidence").cloned().unwrap_or(json!(0)),
                }));
            }
        }
        if year.is_some_and(|year| year != 0) {
            return Box::pin(self.search_tv_series(name, None)).await;
        }
        None
    }

    /// `getMovieExternalIds()` / `getTvExternalIds()`
    async fn external_ids(&self, kind: &str, id: i64) -> Value {
        match self.request(&format!("/{kind}/{id}/external_ids"), &[self.key()]).await {
            Some(reply) if reply.successful() => reply.json,
            _ => json!([]),
        }
    }

    /// `applyMovieSelection()`: a manually picked movie's ids and title, or none when TMDB
    /// can't be read.
    pub async fn apply_movie_selection(&self, id: i64) -> Option<Value> {
        let ids = self.external_ids("movie", id).await;
        let data = self
            .selected(&format!("/movie/{id}"), id, "TMDB: Failed to get movie details")
            .await?;
        Some(json!({
            "tmdb_id": id,
            "imdb_id": get(&ids, "imdb_id").cloned().unwrap_or(Value::Null),
            "title": get(&data, "title").cloned().unwrap_or(Value::Null),
            "original_title": get(&data, "original_title").cloned().unwrap_or(Value::Null),
            "release_date": get(&data, "release_date").cloned().unwrap_or(Value::Null),
            "confidence": 100,
        }))
    }

    /// `applyTvSeriesSelection()`: a manually picked series' ids and name, or none when TMDB
    /// can't be read.
    pub async fn apply_tv_series_selection(&self, id: i64) -> Option<Value> {
        let ids = self.external_ids("tv", id).await;
        let data = self
            .selected(&format!("/tv/{id}"), id, "TMDB: Failed to get TV series details")
            .await?;
        Some(json!({
            "tmdb_id": id,
            "tvdb_id": get(&ids, "tvdb_id").cloned().unwrap_or(Value::Null),
            "imdb_id": get(&ids, "imdb_id").cloned().unwrap_or(Value::Null),
            "name": get(&data, "name").cloned().unwrap_or(Value::Null),
            "original_name": get(&data, "original_name").cloned().unwrap_or(Value::Null),
            "first_air_date": get(&data, "first_air_date").cloned().unwrap_or(Value::Null),
            "confidence": 100,
        }))
    }

    /// The plain details of a picked movie or series (`/movie/{id}`, `/tv/{id}`).
    async fn selected(&self, path: &str, id: i64, failure: &str) -> Option<Value> {
        let reply = self
            .request(path, &[self.key(), ("language", self.config.language.clone())])
            .await?;
        if !reply.successful() {
            tracing::warn!(tmdb_id = id, status = reply.status, "{failure}");
            return None;
        }
        Some(reply.json)
    }

    /// `getMovieAlternativeTitles()` / `getTvAlternativeTitles()`
    async fn alternative_titles(&self, kind: &str, id: i64) -> Vec<Value> {
        let cache_key = format!("alt:{kind}:{id}");
        if let Some(cached) = self.memo.lock().unwrap().get(&cache_key) {
            return items(Some(cached));
        }
        let field = if kind == "tv" { "results" } else { "titles" };
        let titles = match self
            .request(&format!("/{kind}/{id}/alternative_titles"), &[self.key()])
            .await
        {
            Some(reply) if reply.successful() => get(&reply.json, field).cloned().unwrap_or_else(|| json!([])),
            _ => json!([]),
        };
        self.memo.lock().unwrap().insert(cache_key, titles.clone());
        items(Some(&titles))
    }

    /// `findBestMatch()`
    async fn find_best_match(
        &self,
        results: &[Value],
        search_title: &str,
        search_year: Option<i64>,
        title_field: &str,
        date_field: &str,
        kind: &str,
    ) -> Option<Map<String, Value>> {
        let normalized_search = normalize_for_comparison(&normalize_title(search_title));
        let normalized_full = normalize_for_comparison(search_title);
        let mut best: Option<Map<String, Value>> = None;
        let mut best_score = 0.0_f64;
        let mut best_is_exact = false;
        let mut exact_year: Option<Map<String, Value>> = None;
        let search_year = search_year.filter(|year| *year != 0);

        for result in results {
            let Value::Object(map) = result else { continue };
            let result_title = map
                .get(title_field)
                .filter(|value| !value.is_null())
                .map(json::to_string)
                .unwrap_or_default();
            let result_date = map
                .get(date_field)
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(json!(""));
            let result_year = year_of(&result_date);
            let normalized_result = normalize_for_comparison(&result_title);
            let mut similarity = calculate_similarity(&normalized_search, &normalized_result)
                .max(calculate_similarity(&normalized_full, &normalized_result));
            let mut is_exact = normalized_full == normalized_result;

            let original_field = if map.get("original_name").is_some_and(|value| !value.is_null()) {
                "original_name"
            } else {
                "original_title"
            };
            if let Some(original) = map.get(original_field).filter(|value| !value.is_null())
                && *original != Value::String(result_title.clone())
            {
                let normalized_original = normalize_for_comparison(&json::to_string(original));
                let original_similarity = calculate_similarity(&normalized_search, &normalized_original)
                    .max(calculate_similarity(&normalized_full, &normalized_original));
                if normalized_search == normalized_original || normalized_full == normalized_original {
                    similarity = 100.0;
                    is_exact = is_exact || normalized_full == normalized_original;
                } else {
                    similarity = similarity.max(original_similarity);
                }
            }

            let mut year_score = 0.0;
            let mut is_exact_year = false;
            if let (Some(search_year), Some(result_year)) = (search_year, result_year.filter(|year| *year != 0)) {
                year_score = match (search_year - result_year).abs() {
                    0 => {
                        is_exact_year = true;
                        15.0
                    }
                    1 => 10.0,
                    2 => 5.0,
                    _ => -10.0,
                };
            }
            let popularity = map
                .get("popularity")
                .filter(|value| !value.is_null())
                .map(|value| {
                    (value
                        .as_f64()
                        .unwrap_or_else(|| numbers::numeric(&json::to_string(value)).unwrap_or(0.0))
                        / 10.0)
                        .min(10.0)
                })
                .unwrap_or(0.0);
            let total = similarity + year_score + popularity;
            let confidence = similarity.min(100.0) as i64;

            if (is_exact && !best_is_exact) || (is_exact == best_is_exact && total > best_score) {
                best_score = total;
                let mut candidate = map.clone();
                candidate.insert("_confidence".into(), json!(confidence));
                best = Some(candidate);
                best_is_exact = is_exact;
            }
            if is_exact_year && exact_year.is_none() {
                let mut candidate = map.clone();
                candidate.insert("_confidence".into(), json!(confidence));
                exact_year = Some(candidate);
            }
        }

        let best_confidence = best
            .as_ref()
            .and_then(|best| best.get("_confidence"))
            .map(int_cast)
            .unwrap_or(0);
        if best.is_some() && best_confidence >= self.confidence_threshold {
            return best;
        }
        if let Some(best_match) = &best
            && best_confidence < self.confidence_threshold
            && let Some(id) = best_match.get("id").filter(|id| !empty(Some(id)))
        {
            let titles = self.alternative_titles(kind, int_cast(id)).await;
            if !titles.is_empty()
                && let Some((title, country, confidence)) = match_alternative_title(search_title, &titles)
            {
                let mut matched = best_match.clone();
                matched.insert("_confidence".into(), json!(confidence));
                matched.insert("_matched_via".into(), json!("alternative_title"));
                matched.insert("_alt_title".into(), title);
                matched.insert("_alt_country".into(), country);
                return Some(matched);
            }
        }
        if results.len() == 1
            && let Some(mut exact) = exact_year
        {
            let confidence = exact.get("_confidence").map(int_cast).unwrap_or(0).max(70);
            exact.insert("_confidence".into(), json!(confidence));
            return Some(exact);
        }
        if results.len() == 1 && search_year.is_none() {
            let Value::Object(mut single) = results[0].clone() else {
                return None;
            };
            single.insert("_confidence".into(), json!(best_confidence.max(60)));
            return Some(single);
        }
        None
    }

    /// `findByExternalId($id, 'imdb_id'|'tvdb_id')`'s TMDB id: TMDB's `/find` result, the TV
    /// one when both kinds match and it is at least as popular. (TMDB ids, which `/find`
    /// doesn't take, are the editor's own detail lookups.)
    pub async fn find_tmdb_id(&self, id: &str, source: &str) -> Option<Value> {
        self.find_by_external_id(id, source)
            .await
            .map(|found| found.get("tmdb_id").cloned().unwrap_or(Value::Null))
    }

    /// `findByExternalId($id, 'imdb_id'|'tvdb_id')`: TMDB's `/find` result, normalized
    /// (`normalizeFindResult()`).
    pub async fn find_by_external_id(&self, id: &str, source: &str) -> Option<Value> {
        let id = strings::trim(id);
        let source = strings::trim(source);
        if id.is_empty() || !matches!(source, "imdb_id" | "tvdb_id") {
            return None;
        }
        let query = [
            self.key(),
            ("external_source", source.to_owned()),
            ("language", self.config.language.clone()),
        ];
        let reply = self.request(&format!("/find/{}", urlencode(id)), &query).await?;
        if !reply.successful() {
            tracing::warn!(id, source, status = reply.status, "TMDB find by external id failed");
            return None;
        }
        let first = |key: &str| {
            get(&reply.json, key)
                .and_then(|results| get(results, "0"))
                .filter(|result| result.is_object())
                .cloned()
        };
        let (tv, movie) = (first("tv_results"), first("movie_results"));
        let (chosen, media_type) = match (tv, movie) {
            (None, None) => return None,
            (Some(tv), None) => (tv, "tv"),
            (None, Some(movie)) => (movie, "movie"),
            (Some(tv), Some(movie)) => {
                let popularity = |result: &Value| get(result, "popularity").map_or(0.0, json::float);
                if popularity(&tv) >= popularity(&movie) {
                    (tv, "tv")
                } else {
                    (movie, "movie")
                }
            }
        };
        let field = |key: &str| get(&chosen, key).cloned().unwrap_or(Value::Null);
        let path = |key: &str, size: &str| {
            get(&chosen, key)
                .filter(|path| !empty(Some(path)))
                .map_or(Value::Null, |path| {
                    json!(format!("https://image.tmdb.org/t/p/{size}{}", json::to_string(path)))
                })
        };
        Some(json!({
            "tmdb_id": field("id"),
            "name": field("name"),
            "title": field("title"),
            "original_name": field("original_name"),
            "original_title": field("original_title"),
            "first_air_date": field("first_air_date"),
            "release_date": field("release_date"),
            "overview": field("overview"),
            "poster_url": path("poster_path", "w500"),
            "backdrop_url": path("backdrop_path", "original"),
            "popularity": field("popularity"),
            "_media_type": media_type,
            "_confidence": field("_confidence"),
        }))
    }

    /// `getAllSeasons($id, $withEpisodesFor)`: the series' seasons, with the episodes of up to
    /// 20 of them appended. Empty when TMDB doesn't have the series or the request fails.
    pub async fn all_seasons(&self, id: i64, with_episodes_for: &[i64]) -> Vec<Value> {
        let mut append: Vec<i64> = Vec::new();
        for number in with_episodes_for {
            if !append.contains(number) {
                append.push(*number);
            }
        }
        append.truncate(20);
        let append = append
            .iter()
            .map(|number| format!("season/{number}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut query = vec![self.key(), ("language", self.config.language.clone())];
        query.retain(|(_, value)| !value.is_empty());
        if !append.is_empty() {
            query.push(("append_to_response", append));
        }
        let Some(reply) = self.request(&format!("/tv/{id}"), &query).await else {
            return Vec::new();
        };
        if reply.status == 404 && get(&reply.json, "status_code").is_some_and(|code| code.as_i64() == Some(34)) {
            return Vec::new();
        }
        if !reply.successful() {
            tracing::warn!(
                tmdb_id = id,
                status = reply.status,
                "TMDB: Failed to get TV series for seasons"
            );
            return Vec::new();
        }
        let Some(seasons) = get(&reply.json, "seasons").filter(|seasons| seasons.is_array() || seasons.is_object())
        else {
            return Vec::new();
        };
        items(Some(seasons))
            .into_iter()
            .map(|mut season| {
                let number = get(&season, "season_number").map(json::to_string).unwrap_or_default();
                if let Some(episodes) = get(&reply.json, &format!("season/{number}"))
                    .and_then(|appended| get(appended, "episodes"))
                    .filter(|episodes| episodes.is_array() || episodes.is_object())
                {
                    season["episodes"] = episodes.clone();
                }
                season
            })
            .collect()
    }

    /// `getMovieDetails()`
    pub async fn movie_details(&self, id: i64) -> Option<Value> {
        let query = [
            self.key(),
            ("language", self.config.language.clone()),
            (
                "append_to_response",
                "external_ids,credits,videos,images,recommendations,release_dates".into(),
            ),
            (
                "include_image_language",
                format!("{},en,null", language_prefix(&self.config.language)),
            ),
        ];
        let reply = self.request(&format!("/movie/{id}"), &query).await?;
        if !reply.successful() {
            tracing::warn!(tmdb_id = id, status = reply.status, "TMDB: Failed to get movie details");
            return None;
        }
        let data = reply.json;
        let cast: Vec<Value> = items(get(&data, "credits").and_then(|credits| get(credits, "cast")))
            .into_iter()
            .take(10)
            .map(|person| person.get("name").cloned().unwrap_or(Value::Null))
            .collect();
        let directors: Vec<Value> = items(get(&data, "credits").and_then(|credits| get(credits, "crew")))
            .into_iter()
            .filter(|person| person.get("job").and_then(Value::as_str) == Some("Director"))
            .map(|person| person.get("name").cloned().unwrap_or(Value::Null))
            .collect();
        Some(json!({
            "tmdb_id": get(&data, "id").cloned().unwrap_or(Value::Null),
            "imdb_id": get(&data, "imdb_id").or_else(|| get(&data, "external_ids").and_then(|ids| get(ids, "imdb_id"))).cloned().unwrap_or(Value::Null),
            "title": get(&data, "title").cloned().unwrap_or(Value::Null),
            "original_title": get(&data, "original_title").cloned().unwrap_or(Value::Null),
            "overview": get(&data, "overview").cloned().unwrap_or(Value::Null),
            "poster_url": image(&data, "poster_path", "w500"),
            "backdrop_url": image(&data, "backdrop_path", "original"),
            "logo_url": self.pick_best_logo(items(get(&data, "images").and_then(|images| get(images, "logos")))),
            "release_date": get(&data, "release_date").cloned().unwrap_or(Value::Null),
            "genres": genres(&data),
            "vote_average": get(&data, "vote_average").cloned().unwrap_or(Value::Null),
            "vote_count": get(&data, "vote_count").cloned().unwrap_or(Value::Null),
            "runtime": get(&data, "runtime").cloned().unwrap_or(Value::Null),
            "status": get(&data, "status").cloned().unwrap_or(Value::Null),
            "cast": cast,
            "cast_list": rich_cast(&data),
            "director": directors,
            "youtube_trailer": youtube_trailer(&data, &["Trailer"]),
            "certification": us_certification(&data),
            "studios": companies(get(&data, "production_companies")),
            "recommendations": recommendations(&data, "movie"),
        }))
    }

    /// `getTvSeriesDetails()`
    pub async fn tv_details(&self, id: i64) -> Option<Value> {
        let query = [
            self.key(),
            ("language", self.config.language.clone()),
            (
                "append_to_response",
                "external_ids,credits,videos,images,recommendations,content_ratings".into(),
            ),
            (
                "include_image_language",
                format!("{},en,null", language_prefix(&self.config.language)),
            ),
        ];
        let reply = self.request(&format!("/tv/{id}"), &query).await?;
        if !reply.successful() {
            tracing::warn!(
                tmdb_id = id,
                status = reply.status,
                "TMDB: Failed to get TV series details"
            );
            return None;
        }
        let data = reply.json;
        let credits = get(&data, "credits");
        let cast_names: Vec<String> = items(credits.and_then(|credits| get(credits, "cast")))
            .into_iter()
            .take(10)
            .map(|person| person.get("name").map(json::to_string).unwrap_or_default())
            .collect();
        let cast = if empty(credits.and_then(|credits| get(credits, "cast"))) {
            Value::Null
        } else {
            json!(cast_names.join(", "))
        };
        let directors: Vec<String> = items(credits.and_then(|credits| get(credits, "crew")))
            .into_iter()
            .filter(|person| person.get("job").and_then(Value::as_str) == Some("Director"))
            .map(|person| person.get("name").map(json::to_string).unwrap_or_default())
            .collect();
        let director = if directors.join(", ").is_empty() {
            Value::Null
        } else {
            json!(directors.join(", "))
        };
        let ids = get(&data, "external_ids");
        let rating = items(get(&data, "content_ratings").and_then(|ratings| get(ratings, "results")))
            .into_iter()
            .find(|rating| rating.get("iso_3166_1").and_then(Value::as_str) == Some("US"))
            .and_then(|rating| rating.get("rating").map(json::to_string))
            .map(|rating| php_trim(&rating).to_string())
            .filter(|rating| !rating.is_empty());
        Some(json!({
            "tmdb_id": get(&data, "id").cloned().unwrap_or(Value::Null),
            "tvdb_id": ids.and_then(|ids| get(ids, "tvdb_id")).cloned().unwrap_or(Value::Null),
            "imdb_id": ids.and_then(|ids| get(ids, "imdb_id")).cloned().unwrap_or(Value::Null),
            "name": get(&data, "name").cloned().unwrap_or(Value::Null),
            "original_name": get(&data, "original_name").cloned().unwrap_or(Value::Null),
            "overview": get(&data, "overview").cloned().unwrap_or(Value::Null),
            "poster_url": image(&data, "poster_path", "w500"),
            "backdrop_url": image(&data, "backdrop_path", "original"),
            "logo_url": self.pick_best_logo(items(get(&data, "images").and_then(|images| get(images, "logos")))),
            "first_air_date": get(&data, "first_air_date").cloned().unwrap_or(Value::Null),
            "genres": genres(&data),
            "vote_average": get(&data, "vote_average").cloned().unwrap_or(Value::Null),
            "vote_count": get(&data, "vote_count").cloned().unwrap_or(Value::Null),
            "status": get(&data, "status").cloned().unwrap_or(Value::Null),
            "number_of_seasons": get(&data, "number_of_seasons").cloned().unwrap_or(Value::Null),
            "number_of_episodes": get(&data, "number_of_episodes").cloned().unwrap_or(Value::Null),
            "cast": cast,
            "cast_list": rich_cast(&data),
            "director": director,
            "youtube_trailer": youtube_trailer(&data, &["Trailer", "Teaser"]),
            "certification": rating,
            "networks": companies(get(&data, "networks")),
            "recommendations": recommendations(&data, "tv"),
        }))
    }

    /// `getMovieDetailsWithTvFallback()`
    pub async fn movie_details_with_tv_fallback(&self, id: i64, known_media_type: Option<&str>) -> Option<Value> {
        if known_media_type == Some("tv")
            && let Some(details) = self.tv_as_movie(id).await
        {
            return Some(details);
        }
        if let Some(mut details) = self.movie_details(id).await {
            details["media_type"] = json!("movie");
            return Some(details);
        }
        if known_media_type == Some("tv") {
            return None;
        }
        self.tv_as_movie(id).await
    }

    /// `mapTvDetailsToMovieShape()`
    async fn tv_as_movie(&self, id: i64) -> Option<Value> {
        let tv = self.tv_details(id).await?;
        let field = |name: &str| tv.get(name).cloned().unwrap_or(Value::Null);
        Some(json!({
            "tmdb_id": field("tmdb_id"),
            "imdb_id": field("imdb_id"),
            "title": field("name"),
            "original_title": field("original_name"),
            "overview": field("overview"),
            "poster_url": field("poster_url"),
            "backdrop_url": field("backdrop_url"),
            "logo_url": field("logo_url"),
            "release_date": field("first_air_date"),
            "genres": field("genres"),
            "vote_average": field("vote_average"),
            "vote_count": field("vote_count"),
            "runtime": Value::Null,
            "status": field("status"),
            "cast": field("cast"),
            "cast_list": field("cast_list"),
            "director": field("director"),
            "youtube_trailer": field("youtube_trailer"),
            "certification": field("certification"),
            "studios": field("networks"),
            "recommendations": field("recommendations"),
            "media_type": "tv",
        }))
    }

    /// `pickBestLogo()`: preferred language, then English, then any; highest rated first.
    fn pick_best_logo(&self, logos: Vec<Value>) -> Value {
        let preferred = language_prefix(&self.config.language);
        let rank = |code: Option<&str>| -> i32 {
            match code {
                Some(code) if code == preferred => 0,
                Some("en") => 1,
                _ => 2,
            }
        };
        let mut candidates: Vec<Value> = logos.into_iter().filter(|logo| !empty(logo.get("file_path"))).collect();
        // usort() is stable as of PHP 8
        candidates.sort_by(|a, b| {
            rank(a.get("iso_639_1").and_then(Value::as_str))
                .cmp(&rank(b.get("iso_639_1").and_then(Value::as_str)))
                .then_with(|| {
                    let vote = |logo: &Value| {
                        logo.get("vote_average")
                            .map(|vote| vote.as_f64().unwrap_or(0.0))
                            .unwrap_or(0.0)
                    };
                    vote(b).partial_cmp(&vote(a)).unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        match candidates.first().and_then(|logo| logo.get("file_path")) {
            Some(path) => json!(raster_logo_url(&format!(
                "https://image.tmdb.org/t/p/w500{}",
                json::to_string(path)
            ))),
            None => Value::Null,
        }
    }

    /// `getSeasonDetailsResults()`: each season number's `{status, payload}`, in order.
    pub async fn season_results(&self, id: i64, season_numbers: &[i64]) -> Vec<(i64, Value)> {
        let mut numbers: Vec<i64> = Vec::new();
        for number in season_numbers.iter().copied().filter(|number| *number >= 0) {
            if !numbers.contains(&number) {
                numbers.push(number);
            }
        }
        if id < 1 {
            return numbers
                .into_iter()
                .map(|number| (number, json!({"status": "error"})))
                .collect();
        }
        let mut results: Vec<(i64, Value)> = Vec::new();
        let mut pending = Vec::new();
        for number in numbers {
            match self.memo.lock().unwrap().get(&format!("season:{id}:{number}")) {
                Some(cached) => results.push((number, cached.clone())),
                None => pending.push(number),
            }
        }
        for group in pending.chunks(10) {
            let append: Vec<String> = group
                .iter()
                .flat_map(|number| [format!("season/{number}"), format!("season/{number}/videos")])
                .collect();
            let query = [
                self.key(),
                ("language", self.config.language.clone()),
                ("append_to_response", append.join(",")),
            ];
            let Some(reply) = self.request(&format!("/tv/{id}"), &query).await else {
                results.extend(group.iter().map(|number| (*number, json!({"status": "error"}))));
                continue;
            };
            if reply.status == 404
                && get(&reply.json, "status_code").map(int_cast) == Some(34)
                && get(&reply.json, "status_code").is_some_and(Value::is_i64)
            {
                continue;
            }
            let data = reply.json;
            let listed = get(&data, "seasons").filter(|seasons| seasons.is_array() || seasons.is_object());
            if !reply.status.eq(&200) && !(200..300).contains(&reply.status) || listed.is_none() {
                tracing::warn!(tmdb_id = id, status = reply.status, "TMDB: Failed to get seasons");
                results.extend(group.iter().map(|number| (*number, json!({"status": "error"}))));
                continue;
            }
            // keyBy('season_number'): the last listing of a number wins
            let mut listed_by_number: HashMap<String, Value> = HashMap::new();
            for season in items(listed) {
                if let Some(number) = season
                    .as_object()
                    .and_then(|map| map.get("season_number"))
                    .filter(|value| !value.is_null())
                {
                    listed_by_number.insert(json::to_string(number), season.clone());
                }
            }
            for number in group {
                let Some(listed_season) = listed_by_number.get(&number.to_string()) else {
                    continue;
                };
                let Some(Value::Object(season)) = data.get(format!("season/{number}")) else {
                    let single = self.season_result(id, *number).await;
                    results.push((*number, single));
                    continue;
                };
                let mut season = season.clone();
                if season.get("id").is_none_or(Value::is_null) {
                    season.insert("id".into(), listed_season.get("id").cloned().unwrap_or(Value::Null));
                }
                season.insert(
                    "videos".into(),
                    data.get(format!("season/{number}/videos"))
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                );
                let season = Value::Object(season);
                if !valid_season(&season, *number) {
                    results.push((*number, json!({"status": "error"})));
                    continue;
                }
                let result = json!({"status": "found", "payload": map_season(&season, *number)});
                self.memo
                    .lock()
                    .unwrap()
                    .insert(format!("season:{id}:{number}"), result.clone());
                results.push((*number, result));
            }
        }
        results
    }

    /// `getSeasonDetails()`: the season, or `None` when the request fails.
    pub async fn season_details(&self, id: i64, number: i64) -> Option<Value> {
        let query = [
            self.key(),
            ("language", self.config.language.clone()),
            ("append_to_response", "videos".into()),
        ];
        let reply = self.request(&format!("/tv/{id}/season/{number}"), &query).await?;
        if !reply.successful() {
            tracing::warn!(
                tmdb_id = id,
                season = number,
                status = reply.status,
                "TMDB season details request failed"
            );
            return None;
        }
        Some(map_season(&reply.json, number))
    }

    /// `getSeasonDetailsResult()`
    async fn season_result(&self, id: i64, number: i64) -> Value {
        if id < 1 || number < 0 {
            return json!({"status": "error"});
        }
        let cache_key = format!("season:{id}:{number}");
        if let Some(cached) = self.memo.lock().unwrap().get(&cache_key) {
            return cached.clone();
        }
        let query = [
            self.key(),
            ("language", self.config.language.clone()),
            ("append_to_response", "videos".into()),
        ];
        let Some(reply) = self.request(&format!("/tv/{id}/season/{number}"), &query).await else {
            return json!({"status": "error"});
        };
        if reply.status == 404 && reply.json.get("status_code").and_then(Value::as_i64) == Some(34) {
            let result = json!({"status": "not_found"});
            self.memo.lock().unwrap().insert(cache_key, result.clone());
            return result;
        }
        if !reply.successful() || !valid_season(&reply.json, number) {
            return json!({"status": "error"});
        }
        let result = json!({"status": "found", "payload": map_season(&reply.json, number)});
        self.memo.lock().unwrap().insert(cache_key, result.clone());
        result
    }
}

fn language_prefix(language: &str) -> String {
    String::from_utf8_lossy(&language.as_bytes()[..language.len().min(2)]).into_owned()
}

fn image(data: &Value, field: &str, size: &str) -> Value {
    match get(data, field).filter(|path| !empty(Some(path))) {
        Some(path) => json!(format!("https://image.tmdb.org/t/p/{size}{}", json::to_string(path))),
        None => Value::Null,
    }
}

/// `collect($data['genres'])->pluck('name')->implode(', ')`
fn genres(data: &Value) -> Value {
    let names: Vec<String> = items(get(data, "genres"))
        .into_iter()
        .map(|genre| genre.get("name").map(json::to_string).unwrap_or_default())
        .collect();
    json!(names.join(", "))
}

/// `reshapeRichCast()`
fn rich_cast(data: &Value) -> Value {
    let cast: Vec<Value> = items(get(data, "credits").and_then(|credits| get(credits, "cast")))
        .into_iter()
        .take(15)
        .map(|person| {
            json!({
                "id": person.get("id").filter(|id| !id.is_null()).map(|id| json!(int_cast(id))).unwrap_or(Value::Null),
                "name": person.get("name").filter(|value| !value.is_null()).cloned().unwrap_or(json!("")),
                "character": person.get("character").filter(|value| !value.is_null()).cloned().unwrap_or(json!("")),
                "photo": image(&person, "profile_path", "w185"),
            })
        })
        .collect();
    Value::Array(cast)
}

/// `reshapeCompanies()`
fn companies(companies: Option<&Value>) -> Value {
    Value::Array(
        items(companies)
            .into_iter()
            .filter(|company| !empty(company.get("id")) && !empty(company.get("name")))
            .map(|company| {
                json!({
                    "id": int_cast(&company["id"]),
                    "name": company["name"].clone(),
                    "logo": image(&company, "logo_path", "w300"),
                })
            })
            .collect(),
    )
}

/// `reshapeRecommendations()`
fn recommendations(data: &Value, media_type: &str) -> Value {
    Value::Array(
        items(get(data, "recommendations").and_then(|recommendations| get(recommendations, "results")))
            .into_iter()
            .filter(|result| !empty(result.get("id")))
            .take(12)
            .map(|result| {
                json!({
                    "tmdb_id": int_cast(&result["id"]),
                    "title": get(&result, "title").or_else(|| get(&result, "name")).cloned().unwrap_or(json!("")),
                    "poster_url": image(&result, "poster_path", "w342"),
                    "media_type": media_type,
                })
            })
            .collect(),
    )
}

/// `pickYoutubeTrailer()`
fn youtube_trailer(data: &Value, types: &[&str]) -> Value {
    items(get(data, "videos").and_then(|videos| get(videos, "results")))
        .into_iter()
        .find(|video| {
            video.get("site").and_then(Value::as_str) == Some("YouTube")
                && video
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| types.contains(&kind))
                && !empty(video.get("key"))
        })
        .map(|video| {
            json!(format!(
                "https://www.youtube.com/watch?v={}",
                json::to_string(&video["key"])
            ))
        })
        .unwrap_or(Value::Null)
}

/// `pickUsCertification()`: theatrical, then limited, digital, physical, TV, premiere.
fn us_certification(data: &Value) -> Value {
    let us = items(get(data, "release_dates").and_then(|dates| get(dates, "results")))
        .into_iter()
        .find(|country| country.get("iso_3166_1").and_then(Value::as_str) == Some("US"));
    let releases = items(us.as_ref().and_then(|us| get(us, "release_dates")));
    let priority = |release: &Value| -> i64 {
        match release
            .get("type")
            .filter(|kind| !kind.is_null())
            .map(int_cast)
            .unwrap_or(0)
        {
            3 => 0,
            2 => 1,
            4 => 2,
            5 => 3,
            6 => 4,
            1 => 5,
            _ => 99,
        }
    };
    let mut candidates: Vec<Value> = releases
        .into_iter()
        .filter(|release| !php_trim(&release.get("certification").map(json::to_string).unwrap_or_default()).is_empty())
        .collect();
    candidates.sort_by_key(priority);
    candidates
        .first()
        .and_then(|release| release.get("certification"))
        .map(|certification| json!(php_trim(&json::to_string(certification))))
        .unwrap_or(Value::Null)
}

/// `rasterLogoUrl()`
fn raster_logo_url(url: &str) -> String {
    if !url.starts_with("https://image.tmdb.org/") {
        return url.into();
    }
    if url.len() >= 4 && url[url.len() - 4..].eq_ignore_ascii_case(".svg") {
        format!("{}.png", &url[..url.len() - 4])
    } else {
        url.into()
    }
}

/// `isValidSeasonDetails()`
fn valid_season(data: &Value, number: i64) -> bool {
    let Value::Object(map) = data else { return false };
    let id_ok =
        map.get("id").and_then(Value::as_i64).is_some_and(|id| id >= 1) && map.get("id").is_some_and(Value::is_i64);
    let number_ok = map.get("season_number").and_then(Value::as_i64) == Some(number)
        && map.get("season_number").is_some_and(Value::is_i64);
    let episodes_ok = map
        .get("episodes")
        .and_then(Value::as_array)
        .is_some_and(|episodes| episodes.iter().all(|episode| episode.is_object() || episode.is_array()));
    id_ok && number_ok && episodes_ok
}

/// `mapSeasonDetails()`
fn map_season(data: &Value, number: i64) -> Value {
    let field = |name: &str| data.get(name).cloned().unwrap_or(Value::Null);
    let poster = field("poster_path");
    let episodes: Vec<Value> = items(data.get("episodes"))
        .into_iter()
        .map(|episode| {
            let value = |name: &str| episode.get(name).cloned().unwrap_or(Value::Null);
            json!({
                "id": value("id"),
                "tmdb_id": value("id"),
                "episode_number": value("episode_number"),
                "name": value("name"),
                "overview": value("overview"),
                "air_date": value("air_date"),
                "still_path": value("still_path"),
                "vote_average": value("vote_average"),
                "vote_count": value("vote_count"),
                "runtime": value("runtime"),
            })
        })
        .collect();
    json!({
        "season_id": field("id"),
        "season_number": data.get("season_number").filter(|value| !value.is_null()).cloned().unwrap_or(json!(number)),
        "name": field("name"),
        "overview": field("overview"),
        "air_date": field("air_date"),
        "poster_path": poster.clone(),
        "poster_url": poster.as_str().map(|path| json!(format!("https://image.tmdb.org/t/p/w500{path}"))).unwrap_or(Value::Null),
        "youtube_trailer": youtube_trailer(data, &["Trailer", "Teaser"]),
        "episodes": episodes,
    })
}

/// `trim()`
pub fn php_trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

fn pattern(source: &str) -> Pattern {
    Pattern::compile(source).expect("valid pattern")
}

static NORMALIZE_TITLE: LazyLock<Vec<(Pattern, &'static str)>> = LazyLock::new(|| {
    vec![
        (pattern("/\\s*[●•★☆■□▪▫►▶◄◀→←↑↓✓✔✗✘].*$/u"), ""),
        (
            pattern(
                "/\\s*\\((?:Multi|Dual(?:\\s+Audio)?|Dolby(?:\\s*Atmos)?|Vision|DTS(?:-HD)?|TrueHD|Digital|HDR|HDR10\\+?|Directors?\\s*Cut)\\)/i",
            ),
            "",
        ),
        (pattern("/[\\s\\/|,.:;_!?-]*\\[[^\\]]*\\][\\s\\/|,.:;_!?-]*/u"), " "),
        (pattern("/\\s*\\(\\d{4}\\)\\s*/"), " "),
        (
            pattern(
                "/(?:^|[\\s\\p{P}]+|(?<=[\\s\\p{P}]))(4K\\s*[\\/-]?\\s*U?HD|UHD|FHD|HD|SD|720p|1080p|2160p|4K|REMUX|BluRay|Blu-Ray|BDRip|WEBRip|WEB-DL|HDRip|HDTV|DVDRip)(?:[\\s\\p{P}]+|$)/iu",
            ),
            " ",
        ),
        (pattern("/\\s+\\d[\\d\\s]*-[A-Za-z]+\\s*$/"), ""),
        (pattern("/\\s+-[A-Z][A-Za-z]{1,10}\\s*$/"), ""),
        (
            pattern("/\\s+-\\s+(Die|Der|Das|Ein|Eine|Reich|Zeit|Land|Haus)\\s+\\S+.*$/iu"),
            "",
        ),
        (
            pattern(
                "/\\s+[-\\s]*(VOSTFR|VOSTR|VOST|VFF|VFQ|VF|VO|DE|EN|FR|GER|ENG|FRE|FRA|German|English|French|Fran[cç]ais|Deutsch|Multi|Dual|Audio)\\s*$/iu",
            ),
            "",
        ),
        (pattern("/\\s+\\d{4}\\s*$/"), ""),
    ]
});
static UNICODE_APOSTROPHES: LazyLock<Pattern> = LazyLock::new(|| pattern("/\\x{2018}|\\x{2019}/u"));
static LEADING_JUNK: LazyLock<Pattern> = LazyLock::new(|| pattern("/^[\\s\\-:●•]+/"));
static TRAILING_JUNK: LazyLock<Pattern> = LazyLock::new(|| pattern("/[\\s\\-:●•]+$/"));
static WHITESPACE: LazyLock<Pattern> = LazyLock::new(|| pattern("/\\s+/"));
static YEAR_IN_PARENTHESES: LazyLock<Pattern> = LazyLock::new(|| pattern("/\\s*\\(\\d{4}\\)\\s*/"));
static NOT_LETTER_OR_NUMBER: LazyLock<Pattern> = LazyLock::new(|| pattern("/[^\\p{L}\\p{N}\\s]/u"));
static WHITESPACE_UNICODE: LazyLock<Pattern> = LazyLock::new(|| pattern("/\\s+/"));

/// `preg_replace()`, keeping the subject when matching fails (as callers' `?? $title` would
/// not: PHP leaves null, which later string calls treat as `''`).
fn replace(pattern: &Pattern, subject: &str, replacement: &str) -> String {
    pattern.replace_all(subject, replacement).unwrap_or_default()
}

/// `normalizeTitle()`
pub fn normalize_title(title: &str) -> String {
    let mut title = title.to_string();
    for (pattern, replacement) in NORMALIZE_TITLE.iter() {
        title = replace(pattern, &title, replacement);
    }
    title = title.replace(['\'', '`'], "");
    title = replace(&UNICODE_APOSTROPHES, &title, "");
    title = replace(&LEADING_JUNK, &title, "");
    title = replace(&TRAILING_JUNK, &title, "");
    title = replace(&WHITESPACE, &title, " ");
    php_trim(&title).to_string()
}

/// `normalizeForComparison()`
pub fn normalize_for_comparison(value: &str) -> String {
    let value = value.to_lowercase();
    let value = replace(&YEAR_IN_PARENTHESES, &value, " ");
    let value = replace(&NOT_LETTER_OR_NUMBER, &value, " ");
    let value = replace(&WHITESPACE_UNICODE, &value, " ");
    php_trim(&value).to_string()
}

static YEAR_PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    vec![
        pattern("/\\((\\d{4})\\)/"),
        pattern("/\\s(\\d{4})\\s*(?:4K|UHD|HD|FHD|720p|1080p|2160p)/i"),
        pattern(
            "/\\s(\\d{4})\\s+(?:VOSTFR|VOSTR|VOST|VFF|VFQ|VF|VO|DE|EN|FR|GER|ENG|FRE|FRA|German|English|French|Fran[cç]ais|Deutsch|Multi|Dual|Audio)\\s*$/iu",
        ),
        pattern("/\\s(\\d{4})\\s*$/"),
    ]
});

/// `TmdbService::extractYearFromTitle()`: a plausible year (1900 to next year + 1).
pub fn extract_year_from_title(title: &str) -> Option<i64> {
    let latest = crate::support::app_time::current_year() + 2;
    for pattern in YEAR_PATTERNS.iter() {
        if let Some(year) = pattern.first_group(title).map(|year| numbers::int(&year))
            && (1900..=latest).contains(&year)
        {
            return Some(year);
        }
    }
    None
}

/// `matchAlternativeTitle()`: the title, its country and the confidence.
fn match_alternative_title(search: &str, titles: &[Value]) -> Option<(Value, Value, i64)> {
    let normalized_search = normalize_for_comparison(search);
    for alternative in titles {
        let Some(title) = get(alternative, "title")
            .or_else(|| get(alternative, "name"))
            .filter(|title| !empty(Some(title)))
        else {
            continue;
        };
        let normalized = normalize_for_comparison(&json::to_string(title));
        let country = get(alternative, "iso_3166_1").cloned().unwrap_or(json!("unknown"));
        if normalized_search == normalized {
            return Some((title.clone(), country, 100));
        }
        let similarity = calculate_similarity(&normalized_search, &normalized);
        if similarity >= 90.0 {
            return Some((title.clone(), country, similarity as i64));
        }
    }
    None
}

/// `calculateSimilarity()`: the better of `similar_text()`'s percentage and a `levenshtein()`
/// percentage (for strings under 255 bytes).
pub fn calculate_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 100.0;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let total = a.len() + b.len();
    let mut percent = if total == 0 {
        0.0
    } else {
        similar_text(a, b) as f64 * 2.0 * 100.0 / total as f64
    };
    let max_len = a.len().max(b.len());
    if max_len > 0 && max_len < 255 {
        let distance = levenshtein(a, b) as f64;
        percent = percent.max((1.0 - distance / max_len as f64) * 100.0);
    }
    percent
}

/// PHP's `similar_text()`: the longest common substring (first found), plus the same on
/// each side of it, recursively.
pub fn similar_text(a: &[u8], b: &[u8]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let (mut max, mut position_a, mut position_b) = (0, 0, 0);
    for i in 0..a.len() {
        for j in 0..b.len() {
            let mut length = 0;
            while i + length < a.len() && j + length < b.len() && a[i + length] == b[j + length] {
                length += 1;
            }
            if length > max {
                max = length;
                position_a = i;
                position_b = j;
            }
        }
    }
    if max == 0 {
        return 0;
    }
    max + similar_text(&a[..position_a], &b[..position_b])
        + similar_text(&a[position_a + max..], &b[position_b + max..])
}

/// PHP's `levenshtein()` with unit costs, over bytes.
pub fn levenshtein(a: &[u8], b: &[u8]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, byte_a) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, byte_b) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(byte_a != byte_b);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similar_text_matches_php() {
        // Verified with php -r: 4, 1, and levenshtein() 3
        assert_eq!(similar_text(b"World", b"Word"), 4);
        assert_eq!(similar_text(b"Hello", b"World"), 1);
        assert_eq!(levenshtein(b"kitten", b"sitting"), 3);
    }

    #[test]
    fn normalizes_titles_for_search() {
        assert_eq!(normalize_title("The Matrix (1999) [4K] HD"), "The Matrix");
        assert_eq!(
            normalize_for_comparison("Amélie (2001): Le Fabuleux"),
            "amélie le fabuleux"
        );
    }
}
