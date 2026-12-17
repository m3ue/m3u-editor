//! `ShowMetadataService`: Browse Shows' posters (the local series' covers, then TMDB's TV and
//! movie searches, then TVmaze) and whether an airing's episode is new (aired within two weeks,
//! by TVmaze's episode list). Lookups share the editor's cache keys, so either app reuses the
//! other's answers.

use std::collections::{HashMap, HashSet};

use laravel::http::client;
use laravel::prelude::*;
use laravel::stream::{self, StreamExt};
use laravel::time::Timestamp;
use serde_json::Value;

use crate::dvr::programmes::normalize::clean_for_search;
use crate::models::Series;
use crate::support::hash::md5;
use crate::support::php_cache;
use crate::support::settings::GeneralSettings;

const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p/w342";
const TVMAZE_BASE_URL: &str = "https://api.tvmaze.com";
const CACHE_TTL_SECONDS: i64 = 86_400;
const TVMAZE_EPS_CACHE_TTL_SECONDS: i64 = 432_000;

/// How many lookups run at once (`Http::pool()` sent them all together).
const CONCURRENCY: usize = 10;

/// `LogoCacheService::isPlaceholderUrl($url, 'poster')`: empty, or the default or configured
/// poster placeholder.
fn is_poster_placeholder(url: &str, settings: &GeneralSettings) -> bool {
    if url.is_empty() {
        return true;
    }
    let root = laravel::config().app.url.trim_end_matches('/').to_owned();
    if url == format!("{root}/vod-series-poster-placeholder.png") {
        return true;
    }
    match settings
        .string("vod_series_poster_placeholder_url")
        .filter(|configured| !configured.is_empty())
    {
        Some(configured) => {
            let configured = if crate::support::php_url::is_valid(&configured) {
                configured
            } else if configured.starts_with('/') {
                format!("{root}{configured}")
            } else {
                format!("{root}/storage/{}", configured.trim_start_matches('/'))
            };
            url == configured
        }
        None => false,
    }
}

/// A GET's JSON body, when it answered 2xx; `None` when it failed or couldn't be reached.
async fn get_json(request: client::PendingRequest) -> Option<Value> {
    let response = request.timeout(10.seconds()).send().await.ok()?;
    if !response.successful() {
        tracing::debug!(status = response.status().as_u16(), "show metadata lookup failed");
        return None;
    }
    response.json::<Value>().ok()
}

/// `filterCached()`: each title's cached answer (a hit, the poster or none), else a miss.
async fn cached(titles: &[String], key: impl Fn(&str) -> String) -> (HashMap<String, Option<String>>, Vec<String>) {
    let keys: Vec<String> = titles.iter().map(|title| key(title)).collect();
    let values = php_cache::many(&keys).await;
    let mut hits = HashMap::new();
    let mut misses = Vec::new();
    for (title, value) in titles.iter().zip(values) {
        match value {
            Some(value) => {
                hits.insert(title.clone(), value.as_str().map(str::to_owned));
            }
            None => misses.push(title.clone()),
        }
    }
    (hits, misses)
}

/// `resolvePosters()`: each title's poster, or none.
pub async fn resolve_posters(titles: &[String]) -> HashMap<String, Option<String>> {
    let mut unique: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for title in titles.iter().filter(|title| !title.is_empty()) {
        if seen.insert(title.clone()) {
            unique.push(title.clone());
        }
    }
    let mut results: HashMap<String, Option<String>> = unique.iter().map(|title| (title.clone(), None)).collect();
    if unique.is_empty() {
        return results;
    }
    let settings = GeneralSettings::load().await.ok();
    let mut remaining: Vec<String> = unique;

    // `resolveFromSeriesTable()`
    if let Ok(series) = Series::query()
        .filter(Series::name.is_in(remaining.clone()))
        .filter(Series::cover.is_not_null())
        .filter(Series::cover.ne(""))
        .get()
        .await
    {
        for row in series {
            let Some(cover) = row.cover.filter(|cover| {
                settings
                    .as_ref()
                    .is_none_or(|settings| !is_poster_placeholder(cover, settings))
            }) else {
                continue;
            };
            if let Some(position) = remaining.iter().position(|title| Some(title) == row.name.as_ref()) {
                results.insert(remaining.remove(position), Some(cover));
            }
        }
    }

    // `resolveFromTmdb()`
    if let Some(api_key) = settings
        .as_ref()
        .and_then(|settings| settings.string("tmdb_api_key"))
        .filter(|key| !key.is_empty())
    {
        let base = crate::config::editor()
            .tmdb_base_url
            .unwrap_or_else(|| "https://api.themoviedb.org/3".to_owned());
        let key = |title: &str| format!("showmeta.tmdb.{}", md5(&clean_for_search(title)));
        let (hits, misses) = cached(&remaining, key).await;
        for (title, url) in hits {
            if let Some(url) = url {
                remaining.retain(|candidate| *candidate != title);
                results.insert(title, Some(url));
            }
        }
        let search = |kind: &'static str, titles: Vec<String>| {
            let (base, api_key) = (base.clone(), api_key.clone());
            stream::iter(titles)
                .map(move |title| {
                    let request = client::get(format!("{base}/search/{kind}")).query([
                        ("api_key", api_key.as_str()),
                        ("query", clean_for_search(&title).as_str()),
                    ]);
                    async move {
                        let poster = get_json(request).await.and_then(|body| {
                            body.pointer("/results/0/poster_path")
                                .and_then(Value::as_str)
                                .map(|path| format!("{TMDB_IMAGE_BASE}{path}"))
                        });
                        (title, poster)
                    }
                })
                .buffered(CONCURRENCY)
                .collect::<Vec<_>>()
        };
        let mut still_missing = Vec::new();
        for (title, poster) in search("tv", misses).await {
            match poster {
                Some(url) => {
                    php_cache::put(&key(&title), &Value::String(url.clone()), CACHE_TTL_SECONDS).await;
                    remaining.retain(|candidate| *candidate != title);
                    results.insert(title, Some(url));
                }
                None => still_missing.push(title),
            }
        }
        for (title, poster) in search("movie", still_missing).await {
            let stored = poster.clone().map_or(Value::Null, Value::String);
            php_cache::put(&key(&title), &stored, CACHE_TTL_SECONDS).await;
            if let Some(url) = poster {
                remaining.retain(|candidate| *candidate != title);
                results.insert(title, Some(url));
            }
        }
    }

    // `resolveFromTvMaze()`
    if !remaining.is_empty() {
        let key = |title: &str| format!("showmeta.tvmaze.{}", md5(&clean_for_search(title).to_lowercase()));
        let (hits, misses) = cached(&remaining, key).await;
        for (title, url) in hits {
            if let Some(url) = url {
                results.insert(title, Some(url));
            }
        }
        let found: Vec<(String, Option<String>)> = stream::iter(misses)
            .map(|title| {
                let request = client::get(format!("{TVMAZE_BASE_URL}/singlesearch/shows"))
                    .query([("q", clean_for_search(&title).as_str())]);
                async move {
                    let poster = get_json(request).await.and_then(|show| {
                        show.pointer("/image/original")
                            .or_else(|| show.pointer("/image/medium"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                    (title, poster)
                }
            })
            .buffered(CONCURRENCY)
            .collect()
            .await;
        for (title, poster) in found {
            let stored = poster.clone().map_or(Value::Null, Value::String);
            php_cache::put(&key(&title), &stored, CACHE_TTL_SECONDS).await;
            if poster.is_some() {
                results.insert(title, poster);
            }
        }
    }
    results
}

/// An episode to check: the show, season and episode.
#[derive(Clone, Debug)]
pub struct EpisodeLookup {
    pub title: String,
    pub season: i64,
    pub episode: i64,
}

/// The key a lookup's answer is under: `md5("{title}:{season}:{episode}")`.
pub fn episode_key(title: &str, season: i64, episode: i64) -> String {
    md5(&format!("{title}:{season}:{episode}"))
}

/// `resolveEpisodeIsNew()`: whether each episode aired in the last `threshold_days`, by its
/// `episode_key()`.
pub async fn resolve_episode_is_new(lookups: &[EpisodeLookup], threshold_days: i64) -> HashMap<String, bool> {
    let mut unique: Vec<(String, &EpisodeLookup)> = Vec::new();
    for lookup in lookups {
        let key = episode_key(&lookup.title, lookup.season, lookup.episode);
        if !unique.iter().any(|(existing, _)| *existing == key) {
            unique.push((key, lookup));
        }
    }
    let mut results: HashMap<String, bool> = unique.iter().map(|(key, _)| (key.clone(), false)).collect();
    if unique.is_empty() {
        return results;
    }
    let cutoff = Timestamp::now()
        .checked_sub((threshold_days * 24).hours())
        .unwrap_or_else(|_| Timestamp::now());
    let cutoff_date = &cutoff
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .date()
        .to_string();
    let title_key = |title: &str| md5(&clean_for_search(title).to_lowercase());

    // One TVmaze lookup per show, its episodes cached for five days
    let mut titles: Vec<(String, String)> = Vec::new();
    for (_, lookup) in &unique {
        let key = title_key(&lookup.title);
        if !titles.iter().any(|(existing, _)| *existing == key) {
            titles.push((key, lookup.title.clone()));
        }
    }
    let cache_keys: Vec<String> = titles
        .iter()
        .map(|(key, _)| format!("showmeta.tvmaze_eps.{key}"))
        .collect();
    let cached = php_cache::many(&cache_keys).await;
    let mut episodes: HashMap<String, Vec<Value>> = HashMap::new();
    let mut to_fetch = Vec::new();
    for ((key, title), value) in titles.into_iter().zip(cached) {
        match value {
            Some(Value::Array(list)) => {
                episodes.insert(key, list);
            }
            Some(Value::Object(map)) => {
                // A PHP list with gaps unserializes as a map
                episodes.insert(key, map.into_iter().map(|(_, episode)| episode).collect());
            }
            _ => to_fetch.push((key, title)),
        }
    }
    let fetched: Vec<(String, Vec<Value>)> = stream::iter(to_fetch)
        .map(|(key, title)| {
            let request = client::get(format!("{TVMAZE_BASE_URL}/singlesearch/shows"))
                .query([("q", clean_for_search(&title).as_str()), ("embed", "episodes")]);
            async move {
                let list = get_json(request)
                    .await
                    .and_then(|show| show.pointer("/_embedded/episodes").and_then(Value::as_array).cloned())
                    .unwrap_or_default();
                (key, list)
            }
        })
        .buffered(CONCURRENCY)
        .collect()
        .await;
    for (key, list) in fetched {
        php_cache::put(
            &format!("showmeta.tvmaze_eps.{key}"),
            &Value::Array(list.clone()),
            TVMAZE_EPS_CACHE_TTL_SECONDS,
        )
        .await;
        episodes.insert(key, list);
    }

    let number = |episode: &Value, field: &str| {
        episode.get(field).map_or(-1, |value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                .unwrap_or(-1)
        })
    };
    for (key, lookup) in unique {
        let Some(list) = episodes.get(&title_key(&lookup.title)) else {
            continue;
        };
        let Some(found) = list
            .iter()
            .find(|episode| number(episode, "season") == lookup.season && number(episode, "number") == lookup.episode)
        else {
            continue;
        };
        // Carbon's midnight of the air date is on or after the cutoff: a later date
        if let Some(airdate) = found
            .get("airdate")
            .and_then(Value::as_str)
            .filter(|airdate| airdate.len() >= 10)
        {
            results.insert(key, &airdate[..10] > cutoff_date.as_str());
        }
    }
    results
}
