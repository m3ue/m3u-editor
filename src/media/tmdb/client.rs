//! TMDB requests as the editor's `TmdbService` sends them, behind the rate limit both workers
//! share: a per-second request counter on the worker's Redis connection, windowed by the Redis
//! server's clock (`TmdbService::waitForRateLimit()` uses the same script when the worker is on).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use crate::support::{json, numbers, url};
use laravel::http::client;
use laravel::redis;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const BASE_URL: &str = "https://api.themoviedb.org/3";

/// Unprefixed, like the queue's and the provider slot counter's keys.
const RATE_LIMIT_KEY: &str = "tmdb_requests:window";

/// Counts this request in the current second; 0 means go, otherwise the milliseconds until
/// the next second's window opens.
pub const RATE_LIMIT_SCRIPT: &str = "local now = redis.call('TIME') \
     local key = KEYS[1] .. ':' .. now[1] \
     local count = redis.call('INCR', key) \
     if count == 1 then redis.call('EXPIRE', key, 2) end \
     if count <= tonumber(ARGV[1]) then return 0 end \
     return 1000 - math.floor(tonumber(now[2]) / 1000)";

/// `MAX_DYNAMIC_GROUP_PAGES`
pub const MAX_PAGES: i64 = 10;

/// `TmdbService::TV_NETWORKS`: the networks a series rule may follow, by TMDB id.
pub const TV_NETWORKS: [(i64, &str); 20] = [
    (49, "HBO"),
    (213, "Netflix"),
    (1024, "Amazon Prime Video"),
    (2739, "Disney+"),
    (2552, "Apple TV+"),
    (453, "Hulu"),
    (3186, "HBO Max"),
    (4330, "Paramount+"),
    (3353, "Peacock"),
    (174, "AMC"),
    (88, "FX"),
    (67, "Showtime"),
    (2, "ABC"),
    (6, "NBC"),
    (16, "CBS"),
    (19, "FOX"),
    (4, "BBC One"),
    (56, "Cartoon Network"),
    (13, "Nickelodeon"),
    (54, "Disney Channel"),
];

/// The General Settings' TMDB configuration, read by the editor at hand-off.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub api_key: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_rate_limit")]
    pub rate_limit: i64,
    /// For local testing against a stand-in server; the editor never sends it.
    #[serde(default)]
    pub base_url: Option<String>,
}

fn default_language() -> String {
    "en-US".into()
}

fn default_rate_limit() -> i64 {
    40
}

/// Wait for a slot in the shared per-second TMDB budget. Proceeds when Redis is unavailable,
/// as throttling is best-effort.
pub async fn wait_for_rate_limit(limit: i64) {
    loop {
        let waited: laravel::Result<i64> = async {
            redis::default_connection()?
                .eval(RATE_LIMIT_SCRIPT)
                .key(RATE_LIMIT_KEY)
                .arg(limit.max(1))
                .await
        }
        .await;
        match waited {
            Ok(0) => return,
            Ok(milliseconds) => laravel::task::sleep(Duration::from_millis(milliseconds.clamp(1, 1000) as u64)).await,
            Err(error) => {
                tracing::warn!("TMDB rate limit unavailable: {error}");
                return;
            }
        }
    }
}

/// A TMDB client for one run: identical requests are answered once, as `Cache::remember()`
/// answers them within a sync.
pub struct Client {
    config: Config,
    memo: Mutex<HashMap<String, Value>>,
}

impl Client {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            memo: Mutex::new(HashMap::new()),
        }
    }

    /// `Http::timeout(15)->get($url, $query)->json()`, or none when it fails.
    async fn get(&self, path: &str, query: &[(&str, String)]) -> Option<Value> {
        let mut parameters = vec![
            ("api_key", self.config.api_key.clone()),
            ("language", self.config.language.clone()),
        ];
        parameters.extend(query.iter().cloned());
        let query: Vec<String> = parameters
            .iter()
            .map(|(name, value)| format!("{name}={}", url::urlencode(value)))
            .collect();
        let base = self.config.base_url.as_deref().unwrap_or(BASE_URL);
        let url = format!("{base}{path}?{}", query.join("&"));

        if let Some(cached) = self.memo.lock().unwrap().get(&url) {
            return Some(cached.clone()).filter(|value| !value.is_null());
        }
        wait_for_rate_limit(self.config.rate_limit).await;
        let body = match client::get(&url).timeout(15.seconds()).send().await {
            Ok(response) if (200..300).contains(&response.status().as_u16()) => {
                serde_json::from_slice::<Value>(response.bytes()).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        };
        self.memo.lock().unwrap().insert(url, body.clone());
        Some(body).filter(|value| !value.is_null())
    }

    /// `TmdbService::getMovieGenres()` / `getTvGenres()` (`kind` is `movie` or `tv`): the
    /// canonical genre list, cached for a day in the editor's cache. A failed lookup is empty
    /// and never cached, so an outage doesn't hide the genres for a day.
    pub async fn genres(&self, kind: &str) -> Vec<(i64, String)> {
        let key = format!("tmdb_genres_{kind}_{}", self.config.language);
        let decode = |list: &Value| -> Vec<(i64, String)> {
            list.as_array()
                .map(|genres| {
                    genres
                        .iter()
                        .map(|genre| {
                            let id = genre.get("id").map(int_cast).unwrap_or(0);
                            (id, genre.get("name").map(json::to_string).unwrap_or_default())
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if let Some(cached) = crate::support::php_cache::get(&key).await
            && cached.as_array().is_some_and(|genres| !genres.is_empty())
        {
            return decode(&cached);
        }
        let Some(body) = self.get(&format!("/genre/{kind}/list"), &[]).await else {
            return Vec::new();
        };
        let genres = decode(body.get("genres").unwrap_or(&Value::Null));
        if !genres.is_empty() {
            let cached: Vec<Value> = genres
                .iter()
                .map(|(id, name)| serde_json::json!({"id": id, "name": name}))
                .collect();
            crate::support::php_cache::put(&key, &Value::Array(cached), 24 * 3600).await;
        }
        genres
    }

    /// `TmdbService::getTrending()` (all media, this week), `getPopularMovies()`,
    /// `getPopularTv()` and `getUpcomingMovies()` (`list` is `trending`, `popular_movies`,
    /// `popular_tv` or `upcoming_movies`): the first page, each title as
    /// `normalizeDiscoverResult()` shapes it, cached in the editor's cache (an hour for the
    /// upcoming movies, else 30 minutes). A failed lookup is empty and never cached.
    pub async fn discover_list(&self, list: &str) -> Vec<Value> {
        let (key, path, media_type, seconds) = match list {
            "trending" => ("tmdb_trending_all_week_1", "/trending/all/week", None, 1800),
            "popular_movies" => ("tmdb_popular_movies_1", "/movie/popular", Some("movie"), 1800),
            "popular_tv" => ("tmdb_popular_tv_1", "/tv/popular", Some("tv"), 1800),
            "upcoming_movies" => ("tmdb_upcoming_movies_1", "/movie/upcoming", Some("movie"), 3600),
            _ => return Vec::new(),
        };
        let key = format!("{key}_{}", self.config.language);
        if let Some(Value::Array(cached)) = crate::support::php_cache::get(&key).await {
            return cached;
        }
        let Some(body) = self.get(path, &[("page", "1".to_owned())]).await else {
            return Vec::new();
        };
        let items: Vec<Value> = body
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| {
                let kind = media_type
                    .map(str::to_owned)
                    .or_else(|| item.get("media_type").map(json::to_string))
                    .unwrap_or_else(|| "all".to_owned());
                discover_result(item, &kind)
            })
            .filter(|item| {
                item["tmdb_id"].as_i64().unwrap_or(0) > 0
                    && (media_type.is_some() || matches!(item["media_type"].as_str(), Some("movie" | "tv")))
            })
            .collect();
        crate::support::php_cache::put(&key, &Value::Array(items.clone()), seconds).await;
        items
    }

    /// `TmdbService::discoverMovies()` / `discoverTv()` (`kind` is `movie` or `tv`): a page of
    /// titles matching TMDB's discover filters (most popular first unless `sort_by` says
    /// otherwise), each as `normalizeDiscoverResult()` shapes it, with how many pages there
    /// are. Kept 30 minutes; a failed lookup is empty and never kept.
    pub async fn discover_page(&self, kind: &str, params: &[(&str, String)]) -> (Vec<Value>, i64) {
        let mut query = vec![("sort_by", "popularity.desc".to_owned())];
        for (name, value) in params {
            query.retain(|(existing, _)| existing != name);
            query.push((name, value.clone()));
        }
        let signature: Vec<String> = query.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let key = format!(
            "rust.tmdb_discover_{kind}_{}_{}",
            crate::support::hash::md5(&signature.join("&")),
            self.config.language
        );
        if let Some(cached) = laravel::cache::get::<(Vec<Value>, i64)>(&key).await.ok().flatten() {
            return cached;
        }
        let Some(body) = self.get(&format!("/discover/{kind}"), &query).await else {
            return (Vec::new(), 0);
        };
        let results: Vec<Value> = body
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| discover_result(item, kind))
            .filter(|item| item["tmdb_id"].as_i64().unwrap_or(0) > 0)
            .collect();
        let found = (results, body.get("total_pages").map_or(1, int_cast));
        let _ = laravel::cache::put(&key, &found, 30.minutes()).await;
        found
    }

    /// `TmdbService::getTvExternalIds()`: the show's TVDB id, when TMDB knows it.
    pub async fn tv_tvdb_id(&self, tmdb_id: i64) -> Option<i64> {
        self.get(&format!("/tv/{tmdb_id}/external_ids"), &[])
            .await?
            .get("tvdb_id")
            .map(int_cast)
            .filter(|id| *id > 0)
    }

    /// `TmdbService::getWatchProviders()` (`kind` is `movie` or `tv`): the region's streaming
    /// services by TMDB's display priority, cached for a day in the editor's cache. A failed
    /// lookup is empty and never cached (PHP's cached it for the day).
    pub async fn watch_providers(&self, kind: &str, region: &str) -> Vec<(i64, String)> {
        let key = format!("tmdb_watch_providers_{kind}_{region}");
        let decode = |list: &Value| -> Vec<(i64, String)> {
            list.as_array()
                .map(|providers| {
                    providers
                        .iter()
                        .map(|provider| {
                            let id = provider.get("id").map(int_cast).unwrap_or(0);
                            (id, provider.get("name").map(json::to_string).unwrap_or_default())
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if let Some(cached) = crate::support::php_cache::get(&key).await
            && cached.as_array().is_some_and(|providers| !providers.is_empty())
        {
            return decode(&cached);
        }
        let Some(body) = self
            .get(
                &format!("/watch/providers/{kind}"),
                &[("watch_region", region.to_owned())],
            )
            .await
        else {
            return Vec::new();
        };
        let mut results: Vec<&Value> = body
            .get("results")
            .and_then(Value::as_array)
            .map(|results| results.iter().collect())
            .unwrap_or_default();
        // sortBy('display_priority'), which keeps the order of ties
        results.sort_by_key(|provider| provider.get("display_priority").map(int_cast).unwrap_or(0));
        let providers: Vec<Value> = results
            .iter()
            .map(|provider| {
                let logo = provider
                    .get("logo_path")
                    .map(json::to_string)
                    .filter(|path| !path.is_empty())
                    .map(|path| format!("https://image.tmdb.org/t/p/w45{path}"));
                serde_json::json!({
                    "id": provider.get("provider_id").map(int_cast).unwrap_or(0),
                    "name": provider.get("provider_name").map(json::to_string).unwrap_or_default(),
                    "logo": logo,
                })
            })
            .collect();
        if !providers.is_empty() {
            crate::support::php_cache::put(&key, &Value::Array(providers.clone()), 24 * 3600).await;
        }
        decode(&Value::Array(providers))
    }

    /// A results page's titles (`normalizeDiscoverResult()` then `tmdb_id > 0`), with each
    /// item's media type (trending lists mix movies and shows).
    async fn page(&self, path: &str, query: &[(&str, String)], media_type: &str) -> (Vec<Found>, Option<i64>) {
        let Some(json) = self.get(path, query).await else {
            return (Vec::new(), Some(0));
        };
        let items = json
            .get("results")
            .and_then(Value::as_array)
            .map(|results| {
                results
                    .iter()
                    .map(|item| {
                        let kind = item
                            .get("media_type")
                            .filter(|kind| !kind.is_null())
                            .map(json::to_string)
                            .unwrap_or_else(|| media_type.into());
                        Found::new(item, kind, media_type)
                    })
                    .filter(|found| found.id > 0)
                    .collect()
            })
            .unwrap_or_default();
        let total_pages = json.get("total_pages").filter(|total| !total.is_null()).map(int_cast);
        (items, total_pages)
    }

    /// Pages 1..=`pages` of a list endpoint; trending keeps only movies and shows.
    async fn pages(&self, path: &str, media_type: &str, pages: i64, movies_and_shows_only: bool) -> Vec<Found> {
        let mut ids = Vec::new();
        for page in 1..=pages {
            let (items, _) = self.page(path, &[("page", page.to_string())], media_type).await;
            ids.extend(
                items
                    .into_iter()
                    .filter(|found| !movies_and_shows_only || found.kind == "movie" || found.kind == "tv"),
            );
        }
        ids
    }

    /// `collectDiscoverPages()`: stop once TMDB reports no more pages.
    async fn discover(&self, path: &str, params: &[(&str, String)], media_type: &str, max_pages: i64) -> Vec<Found> {
        let mut all = Vec::new();
        let mut total_pages = i64::MAX;
        let mut page = 1;
        while page <= max_pages && page <= total_pages {
            let mut query = vec![("sort_by", "popularity.desc".to_string())];
            // array_merge(): the rule's params override the default sort
            for (name, value) in params {
                query.retain(|(existing, _)| existing != name);
                query.push((name, value.clone()));
            }
            query.push(("page", page.to_string()));
            let (items, total) = self.page(path, &query, media_type).await;
            all.extend(items);
            total_pages = total.unwrap_or(1);
            page += 1;
        }
        all
    }

    /// `TmdbService::collectDynamicGroupResults()`' TMDB ids, unique in first-seen order.
    pub async fn dynamic_group_ids(&self, kind: &str, source: &str, params: &Value) -> Vec<String> {
        self.dynamic_group_results(kind, source, params)
            .await
            .into_iter()
            .map(|found| found.id.to_string())
            .collect()
    }

    /// `TmdbService::collectDynamicGroupResults()`: the rule's titles, unique by TMDB id in
    /// first-seen order.
    pub async fn dynamic_group_results(&self, kind: &str, source: &str, params: &Value) -> Vec<Found> {
        let param = |name: &str| params.get(name).filter(|value| !value.is_null());
        let pages = param("pages").map(int_cast).unwrap_or(3).clamp(1, MAX_PAGES);
        let series = kind == "series";
        let mut ids: Vec<Found> = Vec::new();

        match source {
            "trending" => {
                let media_type = if series { "tv" } else { "movie" };
                let window = param("time_window")
                    .map(json::to_string)
                    .unwrap_or_else(|| "week".into());
                ids = self
                    .pages(&format!("/trending/{media_type}/{window}"), media_type, pages, true)
                    .await;
            }
            "popular" => {
                let path = if series { "/tv/popular" } else { "/movie/popular" };
                ids = self.pages(path, media(series), pages, false).await;
            }
            "now_playing" if !series => ids = self.pages("/movie/now_playing", "movie", pages, false).await,
            "upcoming" if !series => ids = self.pages("/movie/upcoming", "movie", pages, false).await,
            "top_genre" => {
                let genre = param("genre_id").map(int_cast).unwrap_or(0);
                if genre > 0 {
                    let query = [
                        ("with_genres", genre.to_string()),
                        ("sort_by", "vote_average.desc".to_string()),
                        ("vote_count.gte", "200".to_string()),
                    ];
                    ids = self.discover(discover_path(series), &query, media(series), pages).await;
                }
            }
            "tmdb_network" if series => {
                let network = param("network_id").map(int_cast).unwrap_or(0);
                if network > 0 {
                    ids = self
                        .discover("/discover/tv", &[("with_networks", network.to_string())], "tv", pages)
                        .await;
                }
            }
            "provider" => {
                let provider = param("provider_id").map(int_cast).unwrap_or(0);
                if provider > 0 {
                    let region = param("region")
                        .map(json::to_string)
                        .unwrap_or_else(|| "US".into())
                        .to_uppercase();
                    let query = [("with_watch_providers", provider.to_string()), ("watch_region", region)];
                    ids = self.discover(discover_path(series), &query, media(series), pages).await;
                }
            }
            _ => {}
        }

        let mut seen = HashSet::new();
        ids.into_iter().filter(|found| seen.insert(found.id)).collect()
    }
}

/// A title TMDB listed (`normalizeDiscoverResult()`'s id, title and year).
#[derive(Debug, Clone)]
pub struct Found {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub year: Option<String>,
}

impl Found {
    /// Normalized as the list's media type reads it (a show's name and first air date).
    fn new(item: &Value, kind: String, media_type: &str) -> Self {
        let text = |name: &str| item.get(name).filter(|value| !value.is_null()).map(json::to_string);
        let tv = media_type == "tv";
        let (first, second, date) = if tv {
            ("name", "title", "first_air_date")
        } else {
            ("title", "name", "release_date")
        };
        Self {
            id: item.get("id").map(int_cast).unwrap_or(0),
            kind,
            title: text(first)
                .or_else(|| text(second))
                .unwrap_or_else(|| "Unknown".to_owned()),
            year: text(date)
                .filter(|date| !date.is_empty())
                .map(|date| date.chars().take(4).collect()),
        }
    }
}

fn discover_path(series: bool) -> &'static str {
    if series { "/discover/tv" } else { "/discover/movie" }
}

fn media(series: bool) -> &'static str {
    if series { "tv" } else { "movie" }
}

/// PHP's `(int)` of a decoded JSON value.
fn int_cast(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(string) => numbers::int(string),
        Value::Bool(bool) => i64::from(*bool),
        Value::Array(items) => i64::from(!items.is_empty()),
        Value::Object(map) => i64::from(!map.is_empty()),
        Value::Null => 0,
    }
}

/// `TmdbService::normalizeDiscoverResult()`.
fn discover_result(item: &Value, media_type: &str) -> Value {
    let text = |key: &str| item.get(key).filter(|value| !value.is_null()).map(json::to_string);
    let (title, date) = if media_type == "tv" {
        (text("name").or_else(|| text("title")), text("first_air_date"))
    } else {
        (text("title").or_else(|| text("name")), text("release_date"))
    };
    let image = |key: &str, size: &str| {
        text(key)
            .filter(|path| !path.is_empty())
            .map(|path| format!("https://image.tmdb.org/t/p/{size}{path}"))
    };
    let vote = item
        .get("vote_average")
        .and_then(Value::as_f64)
        .filter(|vote| *vote > 0.0)
        .map(|vote| (vote * 10.0).round() / 10.0);
    serde_json::json!({
        "tmdb_id": item.get("id").map(int_cast).unwrap_or(0),
        "title": title.unwrap_or_else(|| "Unknown".to_owned()),
        "media_type": media_type,
        "year": date.filter(|date| !date.is_empty()).map(|date| date.chars().take(4).collect::<String>()),
        "overview": text("overview"),
        "poster_url": image("poster_path", "w500"),
        "backdrop_url": image("backdrop_path", "original"),
        "vote_average": vote,
        "genre_ids": item.get("genre_ids").cloned().unwrap_or(serde_json::json!([])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casts_like_php() {
        assert_eq!(int_cast(&serde_json::json!("12abc")), 12);
        assert_eq!(int_cast(&serde_json::json!(3.9)), 3);
        assert_eq!(url::urlencode("en US"), "en+US");
    }
}
