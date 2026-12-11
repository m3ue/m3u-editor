//! `App\Services\Arr`: the Radarr and Sonarr calls content requests make (`ArrService::make()`
//! and the services' `search()`, `checkExists()`, `add()`, `fetchEpisodeData()` and
//! `fetchQueue()`).

use std::collections::BTreeMap;

use laravel::crypt;
use laravel::http::client::{self, PendingRequest};
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use crate::media::tmdb::matching::empty;
use crate::models::ArrIntegration;
use crate::support::{json as php, numbers};

/// Which Arr an integration is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Radarr,
    Sonarr,
}

/// A Radarr or Sonarr server.
pub struct Arr<'a> {
    integration: &'a ArrIntegration,
    pub kind: Kind,
}

/// A library title (`checkExists()`).
pub struct Exists {
    pub id: i64,
    /// Radarr's `hasFile` (Sonarr's lookup never says).
    pub has_file: bool,
}

/// `$series['seasonNumber' => ['episodeNumber' => hasFile]]` (`fetchEpisodeData()['status']`).
pub type EpisodeStatus = BTreeMap<i64, BTreeMap<i64, bool>>;

/// `$array[$key] ?? null`
fn get<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.get(key).filter(|value| !value.is_null())
}

fn field(value: &Value, key: &str) -> Value {
    get(value, key).cloned().unwrap_or(Value::Null)
}

/// A decoded body's items (`collect($response->json() ?? [])`).
fn items(body: &Value) -> Vec<Value> {
    match body {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

impl<'a> Arr<'a> {
    /// `ArrService::make()`.
    pub fn make(integration: &'a ArrIntegration) -> laravel::Result<Self> {
        let kind = match integration.r#type.as_deref() {
            Some("radarr") => Kind::Radarr,
            Some("sonarr") => Kind::Sonarr,
            other => {
                return Err(laravel::Error::msg(format!(
                    "Unsupported arr type: {}",
                    other.unwrap_or_default()
                )));
            }
        };
        Ok(Self { integration, kind })
    }

    /// `X-Api-Key` auth on the `/api/v3` base path (the key decrypted as the request is built).
    fn base(&self) -> laravel::Result<PendingRequest> {
        let api_key = crypt::decrypt_string(self.integration.api_key.as_deref().unwrap_or_default())?;
        let url = self
            .integration
            .url
            .as_deref()
            .unwrap_or_default()
            .trim_end_matches('/');
        Ok(client::base_url(format!("{url}/api/v3"))
            .accept_json()
            .header("X-Api-Key", api_key))
    }

    /// `client()`: 30 seconds, two attempts a second apart, failing on an error status.
    fn client(&self) -> laravel::Result<PendingRequest> {
        Ok(self.base()?.timeout(30.seconds()).retry(2, 1.seconds()))
    }

    async fn json(request: PendingRequest) -> laravel::Result<Value> {
        let response = request.send().await?;
        Ok(serde_json::from_slice(response.bytes())
            .map(php::decoded_as_array)
            .unwrap_or(Value::Null))
    }

    /// `search()`: the lookup endpoint's titles, as `parseSearchResponse()` shapes them.
    pub async fn search(&self, term: &str) -> laravel::Result<Vec<Value>> {
        let endpoint = match self.kind {
            Kind::Radarr => "/movie/lookup",
            Kind::Sonarr => "/series/lookup",
        };
        let body = Self::json(self.client()?.get(endpoint).query([("term", term)])).await?;
        Ok(items(&body)
            .iter()
            .map(|item| match self.kind {
                Kind::Radarr => radarr_item(item),
                Kind::Sonarr => sonarr_item(item),
            })
            .collect())
    }

    /// `checkExists()`: the library title with this TMDB (Radarr) or TVDB (Sonarr) id.
    pub async fn check_exists(&self, external_id: i64) -> laravel::Result<Option<Exists>> {
        let request = match self.kind {
            Kind::Radarr => self.client()?.get("/movie").query([("tmdbId", external_id)]),
            Kind::Sonarr => self
                .client()?
                .get("/series/lookup")
                .query([("term", format!("tvdb:{external_id}"))]),
        };
        let body = Self::json(request).await?;
        let first = body.get(0).filter(|first| !first.is_null());
        Ok(first.and_then(|first| {
            get(first, "id").map(|id| Exists {
                id: php::int(id),
                has_file: self.kind == Kind::Radarr && first.get("hasFile") == Some(&Value::Bool(true)),
            })
        }))
    }

    /// `add()` (through `safeCall()`): what the Arr created (its decoded body, `[]` when not
    /// JSON), or `None` when it didn't take the title.
    pub async fn add(&self, payload: &Map<String, Value>) -> Option<Value> {
        let value = |key: &str| payload.get(key).filter(|value| !value.is_null());
        let quality_profile_id = value("qualityProfileId")
            .map_or_else(|| i64::from(self.integration.quality_profile_id.unwrap_or(0)), php::int);
        let root_folder_path = value("rootFolderPath")
            .cloned()
            .or_else(|| self.integration.root_folder_path.clone().map(Value::String))
            .unwrap_or(Value::Null);
        if quality_profile_id == 0 || !php::truthy(&root_folder_path) {
            tracing::warn!(
                integration_id = self.integration.id,
                "Arr integration is missing a quality profile or root folder"
            );
            return None;
        }
        let or = |key: &str, default: Value| value(key).cloned().unwrap_or(default);
        let (path, body) = match self.kind {
            Kind::Radarr => (
                "/movie",
                json!({
                    "tmdbId": or("tmdbId", Value::Null),
                    "title": or("title", Value::Null),
                    "titleSlug": or("titleSlug", Value::Null),
                    "images": or("images", json!([])),
                    "qualityProfileId": quality_profile_id,
                    "rootFolderPath": root_folder_path,
                    "minimumAvailability": or("minimumAvailability", json!("released")),
                    "monitored": true,
                    "addOptions": { "searchForMovie": or("searchForMovie", json!(true)) },
                }),
            ),
            Kind::Sonarr => {
                let mut body = json!({
                    "tvdbId": or("tvdbId", Value::Null),
                    "title": or("title", Value::Null),
                    "titleSlug": or("titleSlug", Value::Null),
                    "qualityProfileId": quality_profile_id,
                    "rootFolderPath": root_folder_path,
                    "monitored": true,
                    "addOptions": { "searchForMissingEpisodes": or("searchForMissingEpisodes", json!(true)) },
                });
                if !empty(payload.get("seasons")) {
                    body["seasons"] = or("seasons", Value::Null);
                }
                ("/series", body)
            }
        };
        let sent = match self.client() {
            Ok(client) => client.post(path).json(body).send().await.map_err(laravel::Error::from),
            Err(error) => Err(error),
        };
        match sent {
            Ok(response) => Some(
                serde_json::from_slice(response.bytes())
                    .map(php::decoded_as_array)
                    .unwrap_or(Value::Null),
            ),
            Err(error) => {
                tracing::warn!(integration_id = self.integration.id, "ArrService: add failed: {error}");
                None
            }
        }
    }

    /// `fetchEpisodeData()['status']`: whether each of a library series' episodes has a file.
    pub async fn episode_status(&self, series_id: i64) -> laravel::Result<EpisodeStatus> {
        let body = Self::json(self.client()?.get("/episode").query([("seriesId", series_id)])).await?;
        let mut status = EpisodeStatus::new();
        for episode in items(&body) {
            let season = get(&episode, "seasonNumber").map_or(0, php::int);
            let number = get(&episode, "episodeNumber").map_or(0, php::int);
            let has_file = episode.get("hasFile") == Some(&Value::Bool(true));
            status.entry(season).or_default().insert(number, has_file);
        }
        Ok(status)
    }

    /// `testConnection()`: whether `/system/status` answers, or why not.
    pub async fn test_connection(&self) -> Result<(), String> {
        let request = self.client().map_err(|error| error.to_string())?;
        match request.get("/system/status").send().await {
            Ok(response) if response.successful() => Ok(()),
            Ok(response) => Err(format!("Server returned status: {}", response.status().as_u16())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Radarr's `fetchMovie()`: the library movie, `None` when Radarr has no such id.
    pub async fn fetch_movie(&self, movie_id: i64) -> laravel::Result<Option<Value>> {
        match self.client()?.get(format!("/movie/{movie_id}")).send().await {
            Ok(response) => Ok(Some(
                serde_json::from_slice(response.bytes())
                    .map(php::decoded_as_array)
                    .unwrap_or(Value::Null),
            )),
            Err(client::Error::Status(response)) if response.status().as_u16() == 404 => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Radarr's `deleteMovie()` (through `safeCall()`): the movie and its files removed, without
    /// an import exclusion so it can be added again. Whether it went.
    pub async fn delete_movie(&self, movie_id: i64) -> bool {
        let deleted = match self.client() {
            Ok(request) => request
                .delete(format!("/movie/{movie_id}?deleteFiles=true&addImportExclusion=false"))
                .send()
                .await
                .map(|_| ())
                .map_err(laravel::Error::from),
            Err(error) => Err(error),
        };
        self.logged(deleted, "delete movie")
    }

    /// Radarr's `unmonitorMovie()` (through `safeCall()`): the movie no longer monitored, its
    /// files untouched. A movie that's gone counts as done.
    pub async fn unmonitor_movie(&self, movie_id: i64) -> bool {
        let unmonitored = async {
            let Some(mut movie) = self.fetch_movie(movie_id).await? else {
                return Ok(());
            };
            if let Some(movie) = movie.as_object_mut() {
                movie.insert("monitored".into(), Value::Bool(false));
            }
            self.client()?
                .put(format!("/movie/{movie_id}"))
                .json(movie)
                .send()
                .await?;
            Ok(())
        };
        self.logged(unmonitored.await, "unmonitor movie")
    }

    /// Sonarr's `unmonitorEpisode()` (through `safeCall()`): the episode no longer monitored.
    /// One Sonarr hasn't indexed yet counts as done.
    pub async fn unmonitor_episode(&self, series_id: i64, season: i64, episode: i64) -> bool {
        let unmonitored = async {
            // `resolveEpisodeId()`, one attempt
            let body = Self::json(
                self.client()?
                    .get("/episode")
                    .query([("seriesId", series_id), ("seasonNumber", season)]),
            )
            .await?;
            let Some(episode_id) = items(&body)
                .iter()
                .find(|item| get(item, "episodeNumber").is_some_and(|number| php::int(number) == episode))
                .and_then(|item| get(item, "id").map(php::int))
            else {
                return Ok(());
            };
            self.client()?
                .put("/episode/monitor")
                .json(json!({"episodeIds": [episode_id], "monitored": false}))
                .send()
                .await?;
            Ok(())
        };
        self.logged(unmonitored.await, "unmonitor episode")
    }

    /// `safeCall()`'s logging: whether the call worked.
    fn logged(&self, outcome: laravel::Result<()>, operation: &str) -> bool {
        match outcome {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    integration_id = self.integration.id,
                    "ArrService: {operation} failed: {error}"
                );
                false
            }
        }
    }

    /// `fetchQueue()`: the download queue (5 seconds, one attempt, empty on an error status).
    pub async fn queue(&self) -> laravel::Result<Vec<Value>> {
        let request = match self.kind {
            Kind::Radarr => self.base()?.get("/queue").query([("includeMovie", "true")]),
            Kind::Sonarr => self
                .base()?
                .get("/queue")
                .query([("includeSeries", "true"), ("includeEpisode", "true")]),
        };
        let response = request.timeout(5.seconds()).send().await?;
        if !response.status().is_success() {
            return Ok(Vec::new());
        }
        let body: Value = serde_json::from_slice(response.bytes())
            .map(php::decoded_as_array)
            .unwrap_or(Value::Null);
        Ok(items(&field(&body, "records"))
            .iter()
            .map(|record| queue_record(record, self.kind))
            .collect())
    }
}

/// The poster Arrs call `fanart`: its remote URL.
fn fanart(item: &Value) -> Value {
    items(&field(item, "images"))
        .into_iter()
        .find(|image| {
            image
                .get("coverType")
                .is_some_and(|kind| php::loose_eq(kind, &json!("fanart")))
        })
        .map_or(Value::Null, |image| field(&image, "remoteUrl"))
}

/// `round((float) $value, 1)` with the vote count, from a rating source.
fn rating(ratings: &Value, source: &str) -> Value {
    json!({
        "value": numbers::round(php::float(&field(ratings, "value")), 1),
        "votes": php::int(&field(ratings, "votes")),
        "source": source,
    })
}

fn library_id(item: &Value) -> Value {
    get(item, "id").map_or(Value::Null, |id| json!(php::int(id)))
}

/// `RadarrService::parseSearchResponse()` for one title.
fn radarr_item(item: &Value) -> Value {
    let ratings = field(item, "ratings");
    let imdb = field(&ratings, "imdb");
    let tmdb = field(&ratings, "tmdb");
    let rating = if !empty(get(&imdb, "value")) {
        rating(&imdb, "imdb")
    } else if !empty(get(&tmdb, "value")) {
        rating(&tmdb, "tmdb")
    } else {
        Value::Null
    };
    json!({
        "tmdbId": field(item, "tmdbId"),
        "title": get(item, "title").cloned().unwrap_or(json!("Unknown")),
        "titleSlug": field(item, "titleSlug"),
        "year": field(item, "year"),
        "overview": field(item, "overview"),
        "poster": field(item, "remotePoster"),
        "fanart": fanart(item),
        "runtime": field(item, "runtime"),
        "genres": get(item, "genres").cloned().unwrap_or(json!([])),
        "certification": field(item, "certification"),
        "rating": rating,
        "existsInLibrary": get(item, "id").is_some(),
        "libraryId": library_id(item),
        "images": get(item, "images").cloned().unwrap_or(json!([])),
    })
}

/// `SonarrService::parseSearchResponse()` for one title.
fn sonarr_item(item: &Value) -> Value {
    let ratings = field(item, "ratings");
    let rating = if empty(get(&ratings, "value")) {
        Value::Null
    } else {
        rating(&ratings, "tvdb")
    };
    json!({
        "tvdbId": field(item, "tvdbId"),
        "title": get(item, "title").cloned().unwrap_or(json!("Unknown")),
        "titleSlug": field(item, "titleSlug"),
        "year": field(item, "year"),
        "overview": field(item, "overview"),
        "poster": field(item, "remotePoster"),
        "fanart": fanart(item),
        "seasons": get(item, "seasons").cloned().unwrap_or(json!([])),
        "genres": get(item, "genres").cloned().unwrap_or(json!([])),
        "runtime": field(item, "runtime"),
        "certification": field(item, "certification"),
        "rating": rating,
        "existsInLibrary": get(item, "id").is_some(),
        "libraryId": library_id(item),
    })
}

/// `parseQueueRecords()` for one record (the fields content requests read).
fn queue_record(record: &Value, kind: Kind) -> Value {
    let size = php::int(&field(record, "size"));
    let size_left = php::int(&field(record, "sizeleft"));
    let progress = if size > 0 {
        numbers::round((1.0 - size_left as f64 / size as f64) * 100.0, 0) as i64
    } else {
        0
    };
    let title = field(
        record,
        match kind {
            Kind::Radarr => "movie",
            Kind::Sonarr => "series",
        },
    );
    let external_key = match kind {
        Kind::Radarr => "tmdbId",
        Kind::Sonarr => "tvdbId",
    };
    let quality = get(record, "quality")
        .and_then(|quality| get(quality, "quality"))
        .map_or(Value::Null, |quality| field(quality, "name"));
    json!({
        "externalId": field(&title, external_key),
        "title": get(&title, "title").or_else(|| get(record, "title")).cloned().unwrap_or(json!("Unknown")),
        "status": get(record, "status").cloned().unwrap_or(json!("unknown")),
        "progress": progress.clamp(0, 100),
        "size": size,
        "timeLeft": field(record, "timeleft"),
        "quality": quality,
        "protocol": field(record, "protocol"),
        "trackedDownloadState": field(record, "trackedDownloadState"),
        // Sonarr's, for matching a queued episode
        "seasonNumber": get(record, "episode").and_then(|episode| get(episode, "seasonNumber")).map_or(Value::Null, |number| json!(php::int(number))),
        "episodeNumber": get(record, "episode").and_then(|episode| get(episode, "episodeNumber")).map_or(Value::Null, |number| json!(php::int(number))),
    })
}
