//! TMDB people (`TmdbService::searchPersonIdByName()`, `getPersonDetails()` and
//! `getPersonCombinedCredits()`), each kept for a day.

use std::cmp::Ordering;

use laravel::cache;
use laravel::http::client;
use laravel::prelude::*;
use serde_json::{Value, json};

use super::client::{Config, wait_for_rate_limit};
use crate::support::json;

const BASE_URL: &str = "https://api.themoviedb.org/3";

fn base_url(config: &Config) -> String {
    config.base_url.clone().unwrap_or_else(|| BASE_URL.into())
}

async fn get(config: &Config, path: &str, query: &[(&str, String)]) -> Option<Value> {
    wait_for_rate_limit(config.rate_limit).await;
    let mut params = vec![
        ("api_key", config.api_key.clone()),
        ("language", config.language.clone()),
    ];
    params.extend(query.iter().cloned());
    match client::get(format!("{}{path}", base_url(config)))
        .timeout(15.seconds())
        .query(params)
        .await
    {
        Ok(response) if response.successful() => response.json::<Value>().ok(),
        Ok(_) => None,
        Err(error) => {
            tracing::error!(path, error = %error, "TMDB request error");
            None
        }
    }
}

/// `searchPersonIdByName()`: the top match's id.
pub async fn search_person_id(config: &Config, name: &str) -> laravel::Result<Option<i64>> {
    if name.trim().is_empty() {
        return Ok(None);
    }
    let key = format!(
        "tmdb_person_search_{}",
        crate::support::hash::md5(&format!("{name}_{}", config.language))
    );
    let config = config.clone();
    let name = name.to_owned();
    let id: Option<i64> = cache::remember(&key, 1.day(), async move || {
        let found = get(
            &config,
            "/search/person",
            &[("query", name.clone()), ("include_adult", "false".into())],
        )
        .await;
        Ok(found
            .and_then(|data| data.get("results").and_then(|results| results.get(0)).cloned())
            .filter(|first| !first.is_null())
            .map(|first| first.get("id").map_or(0, json::int)))
    })
    .await?;
    Ok(id.filter(|id| *id != 0))
}

/// `getPersonDetails()`: the person's name, photo and biography.
pub async fn person_details(config: &Config, person_id: i64) -> laravel::Result<Option<Value>> {
    if person_id <= 0 {
        return Ok(None);
    }
    let key = format!("tmdb_person_{person_id}_{}", config.language);
    let config = config.clone();
    cache::remember(&key, 1.day(), async move || {
        let Some(data) = get(&config, &format!("/person/{person_id}"), &[]).await else {
            return Ok(None);
        };
        let field = |name: &str| data.get(name).filter(|value| !value.is_null()).cloned();
        let photo = field("profile_path")
            .filter(json::truthy)
            .map(|path| format!("https://image.tmdb.org/t/p/w185{}", json::to_string(&path)));
        Ok(Some(json!({
            "name": field("name").unwrap_or(json!("Unknown")),
            "photo": photo,
            "bio": field("biography"),
        })))
    })
    .await
}

/// `getPersonCombinedCredits()`: the person's movie and TV credits, newest first.
pub async fn combined_credits(config: &Config, person_id: i64) -> laravel::Result<Vec<Value>> {
    if person_id <= 0 {
        return Ok(Vec::new());
    }
    let key = format!("tmdb_person_combined_credits_{person_id}_{}", config.language);
    let config = config.clone();
    cache::remember(&key, 1.day(), async move || {
        let Some(data) = get(&config, &format!("/person/{person_id}/combined_credits"), &[]).await else {
            return Ok(Vec::new());
        };
        let mut credits: Vec<Value> = crate::playlist::output::items(data.get("cast"))
            .into_iter()
            .map(|item| {
                let field = |name: &str| item.get(name).filter(|value| !value.is_null()).cloned();
                let media_type = field("media_type").map_or_else(|| "movie".to_owned(), |kind| json::to_string(&kind));
                let (title, date) = if media_type == "tv" {
                    (field("name").or_else(|| field("original_name")), field("first_air_date"))
                } else {
                    (field("title").or_else(|| field("original_title")), field("release_date"))
                };
                let date = date.filter(json::truthy).map(|date| json::to_string(&date));
                let year = date.as_ref().map(|date| date.chars().take(4).collect::<String>());
                let year_int = year.as_deref().map_or(0, crate::support::numbers::int);
                json!({
                    "tmdb_id": field("id").map_or(0, |id| json::int(&id)),
                    "title": title.unwrap_or(json!("Unknown")),
                    "media_type": media_type,
                    "character": field("character"),
                    "year": year,
                    "year_int": year_int,
                    "sort_date": date.clone().unwrap_or_else(|| "0000-00-00".into()),
                    "poster_url": field("poster_path").filter(json::truthy).map(|path| format!("https://image.tmdb.org/t/p/w500{}", json::to_string(&path))),
                })
            })
            .filter(|credit| credit.get("tmdb_id").map_or(0, json::int) > 0)
            .collect();
        // `sortByDesc('sort_date')`: PHP compares the dates as strings, ties keep their order
        credits.sort_by(|left, right| {
            let left = left.get("sort_date").and_then(Value::as_str).unwrap_or("");
            let right = right.get("sort_date").and_then(Value::as_str).unwrap_or("");
            match (crate::support::numbers::numeric(left), crate::support::numbers::numeric(right)) {
                (Some(left), Some(right)) => right.partial_cmp(&left).unwrap_or(Ordering::Equal),
                _ => right.as_bytes().cmp(left.as_bytes()),
            }
        });
        Ok(credits)
    })
    .await
}
