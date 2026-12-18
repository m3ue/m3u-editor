//! `TvMazeService::fetchEpisodesByTvdbId()`: a series' episodes from TVMaze by its TVDB id, for
//! Request Content's episode picker.

use laravel::http::client;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::support::strings::strip_tags;

const BASE_URL: &str = "https://api.tvmaze.com";

/// An episode as `parseEpisodes()` shapes it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub season_number: i64,
    pub episode_number: i64,
    pub title: String,
    pub air_date: Option<String>,
    pub overview: Option<String>,
}

async fn get_json(path: String, query: Vec<(&str, String)>, timeout: i64) -> Option<Value> {
    let response = client::get(format!("{BASE_URL}{path}"))
        .query(query)
        .timeout(timeout.seconds())
        .send()
        .await
        .ok()?;
    response.json::<Value>().ok()
}

/// `lookupTvMazeId()`, kept twelve hours.
async fn lookup(tvdb_id: i64) -> laravel::Result<Option<i64>> {
    laravel::cache::remember(&format!("rust.tvmaze_lookup_{tvdb_id}"), 12.hours(), async || {
        Ok(
            get_json("/lookup/shows".to_owned(), vec![("thetvdb", tvdb_id.to_string())], 8)
                .await
                .and_then(|show| show.get("id").and_then(Value::as_i64)),
        )
    })
    .await
}

/// `parseEpisodes()`, flattened in TVMaze's order (by season, then number).
fn parse(body: Option<Value>) -> Vec<Episode> {
    body.as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|episode| {
            let int = |key: &str| episode.get(key).and_then(Value::as_i64).unwrap_or(0);
            let text = |key: &str| episode.get(key).and_then(Value::as_str).map(str::to_owned);
            Episode {
                season_number: int("season"),
                episode_number: int("number"),
                title: text("name").unwrap_or_else(|| "Unknown".to_owned()),
                air_date: text("airdate"),
                overview: text("summary").map(|summary| strip_tags(&summary)),
            }
        })
        .collect()
}

/// The series' episodes (specials included), kept a day; none when TVMaze doesn't know it.
pub async fn episodes_by_tvdb_id(tvdb_id: i64) -> laravel::Result<Vec<Episode>> {
    let Some(tvmaze_id) = lookup(tvdb_id).await? else {
        return Ok(Vec::new());
    };
    laravel::cache::remember(&format!("rust.tvmaze_episodes_{tvmaze_id}"), 24.hours(), async || {
        Ok(parse(
            get_json(
                format!("/shows/{tvmaze_id}/episodes"),
                vec![("specials", "1".to_owned())],
                10,
            )
            .await,
        ))
    })
    .await
}
