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
use crate::support::{json as php, network_guard, numbers};

/// The connection events the webhook turns on (`BaseArrService::WEBHOOK_EVENTS`).
const WEBHOOK_EVENTS: [&str; 6] = [
    "onGrab",
    "onDownload",
    "onUpgrade",
    "onMovieAdded",
    "onSeriesAdd",
    "onManualInteractionRequired",
];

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

/// What `request_episode()` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpisodeRequested {
    /// The series was in the library: the episode searched (its Sonarr id).
    Searched(i64),
    /// The series was just added, its episode left to `RequestArrEpisode`.
    SeriesAdded { series_id: i64, title: String },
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

    /// `X-Api-Key` auth on the `/api/v3` base path (the key decrypted as the request is built),
    /// kept to public addresses unless the owner may reach private ones.
    async fn base(&self) -> laravel::Result<PendingRequest> {
        let api_key = crypt::decrypt_string(self.integration.api_key.as_deref().unwrap_or_default())?;
        let url = self
            .integration
            .url
            .as_deref()
            .unwrap_or_default()
            .trim_end_matches('/');
        let request = client::base_url(format!("{url}/api/v3"))
            .accept_json()
            .header("X-Api-Key", api_key);
        if network_guard::servers_reach_private(self.integration.user_id).await {
            return Ok(request);
        }
        network_guard::check_server_url(url, false)
            .await
            .map_err(laravel::Error::msg)?;
        Ok(network_guard::public_only(request))
    }

    /// `client()`: 30 seconds, two attempts a second apart, failing on an error status.
    async fn client(&self) -> laravel::Result<PendingRequest> {
        Ok(self.base().await?.timeout(30.seconds()).retry(2, 1.seconds()))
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
        let body = Self::json(self.client().await?.get(endpoint).query([("term", term)])).await?;
        Ok(items(&body)
            .iter()
            .map(|item| match self.kind {
                Kind::Radarr => radarr_item(item),
                Kind::Sonarr => sonarr_item(item),
            })
            .collect())
    }

    /// `fetchLibraryTmdbIds()`: the library's titles by TMDB id, each with whether it's
    /// downloaded (a movie's file, or any of a series' episode files). Empty when the server
    /// can't be read.
    pub async fn library_tmdb_ids(&self) -> BTreeMap<i64, bool> {
        let endpoint = match self.kind {
            Kind::Radarr => "/movie",
            Kind::Sonarr => "/series",
        };
        let Ok(request) = self.client().await else {
            return BTreeMap::new();
        };
        let Ok(body) = Self::json(request.get(endpoint)).await else {
            return BTreeMap::new();
        };
        items(&body)
            .iter()
            .filter_map(|item| {
                let tmdb_id = item.get("tmdbId").map(php::int).filter(|id| *id != 0)?;
                let downloaded = match self.kind {
                    Kind::Radarr => item.get("hasFile") == Some(&Value::Bool(true)),
                    Kind::Sonarr => item.pointer("/statistics/episodeFileCount").map(php::int).unwrap_or(0) > 0,
                };
                Some((tmdb_id, downloaded))
            })
            .collect()
    }

    /// `checkExists()`: the library title with this TMDB (Radarr) or TVDB (Sonarr) id.
    pub async fn check_exists(&self, external_id: i64) -> laravel::Result<Option<Exists>> {
        let request = match self.kind {
            Kind::Radarr => self.client().await?.get("/movie").query([("tmdbId", external_id)]),
            Kind::Sonarr => self
                .client()
                .await?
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
        let sent = match self.client().await {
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
        let body = Self::json(self.client().await?.get("/episode").query([("seriesId", series_id)])).await?;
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
        let request = self.client().await.map_err(|error| error.to_string())?;
        match request.get("/system/status").send().await {
            Ok(response) if response.successful() => Ok(()),
            Ok(response) => Err(format!("Server returned status: {}", response.status().as_u16())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// `testConnection()` with the version `/system/status` reports (`unknown` when it has none).
    pub async fn status(&self) -> Result<String, String> {
        let request = self.client().await.map_err(|error| error.to_string())?;
        match request.get("/system/status").send().await {
            Ok(response) if response.successful() => {
                let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
                Ok(body
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned())
            }
            Ok(response) => Err(format!("Server returned status: {}", response.status().as_u16())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// A list endpoint's body, or why it couldn't be read: a failed status is an error, not an
    /// empty list (PHP's `fetch*()` returned `[]` for one, so a down server read as empty).
    async fn list(&self, path: &str) -> Result<Value, String> {
        let request = self.client().await.map_err(|error| error.to_string())?;
        match request.get(path).send().await {
            Ok(response) if response.successful() => Ok(serde_json::from_slice(response.bytes())
                .map(php::decoded_as_array)
                .unwrap_or(Value::Null)),
            Ok(response) => Err(format!("Server returned status: {}", response.status().as_u16())),
            Err(error) => Err(error.to_string()),
        }
    }

    /// `fetchQualityProfiles()`: id and name (`Unnamed` without one).
    pub async fn quality_profiles(&self) -> Result<Vec<(i64, String)>, String> {
        let body = self.list("/qualityprofile").await?;
        Ok(items(&body)
            .iter()
            .map(|profile| {
                (
                    get(profile, "id").map_or(0, php::int),
                    get(profile, "name")
                        .and_then(Value::as_str)
                        .unwrap_or("Unnamed")
                        .to_owned(),
                )
            })
            .collect())
    }

    /// `fetchRootFolders()`: the folders' paths.
    pub async fn root_folders(&self) -> Result<Vec<String>, String> {
        let body = self.list("/rootfolder").await?;
        Ok(items(&body)
            .iter()
            .map(|folder| {
                get(folder, "path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect())
    }

    /// `testWebhook()`: the arr sends its test event to `url`, or says why it can't.
    pub async fn test_webhook(&self, url: &str) -> Result<(), String> {
        let existing = self.find_webhook(url).await.map_err(|error| error.to_string())?;
        let resource = self
            .webhook_resource(url, existing)
            .await
            .map_err(|error| error.to_string())?;
        let request = self.base().await.map_err(|error| error.to_string())?;
        Self::webhook_call(request.timeout(30.seconds()).post("/notification/test").json(resource)).await
    }

    /// `registerWebhook()`: the arr's Webhook connection for `url`, made or updated.
    pub async fn register_webhook(&self, url: &str) -> Result<(), String> {
        let existing = self.find_webhook(url).await.map_err(|error| error.to_string())?;
        let id = existing.as_ref().and_then(|existing| get(existing, "id").map(php::int));
        let resource = self
            .webhook_resource(url, existing)
            .await
            .map_err(|error| error.to_string())?;
        let request = self
            .base()
            .await
            .map_err(|error| error.to_string())?
            .timeout(30.seconds());
        let request = match id {
            Some(id) => request.put(format!("/notification/{id}")),
            None => request.post("/notification"),
        };
        Self::webhook_call(request.json(resource)).await
    }

    /// `findWebhook()`: the Webhook connection whose URL ends with `url`'s path (which holds
    /// the secret), so one saved with an older host still counts.
    async fn find_webhook(&self, url: &str) -> laravel::Result<Option<Value>> {
        let path = crate::support::url::path(url);
        let response = self.client().await?.get("/notification").send().await?;
        if !response.successful() {
            return Err(laravel::Error::msg(format!("HTTP {}", response.status().as_u16())));
        }
        let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
        Ok(items(&body).into_iter().find(|connection| {
            get(connection, "implementation").and_then(Value::as_str) == Some("Webhook")
                && items(&field(connection, "fields")).iter().any(|field| {
                    get(field, "name").and_then(Value::as_str) == Some("url")
                        && get(field, "value")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .ends_with(&path)
                })
        }))
    }

    /// `webhookResource()`: a Webhook connection (the arr's template, or `existing`) pointed at
    /// `url` with the handled events on. A new one is named after its secret, as names must be
    /// unique.
    async fn webhook_resource(&self, url: &str, existing: Option<Value>) -> laravel::Result<Value> {
        let mut resource = match existing {
            Some(existing) => existing,
            None => {
                let response = self.client().await?.get("/notification/schema").send().await?;
                let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
                let mut template = items(&body)
                    .into_iter()
                    .find(|schema| get(schema, "implementation").and_then(Value::as_str) == Some("Webhook"))
                    .ok_or_else(|| laravel::Error::msg("This server does not support webhook connections."))?;
                let path = crate::support::url::path(url);
                let secret: String = path.rsplit('/').next().unwrap_or_default().chars().take(8).collect();
                if let Some(template) = template.as_object_mut() {
                    template.insert("name".into(), json!(format!("m3u editor ({secret})")));
                }
                template
            }
        };
        if let Some(object) = resource.as_object_mut() {
            let fields: Vec<Value> = items(&object.get("fields").cloned().unwrap_or(Value::Null))
                .into_iter()
                .map(|mut field| {
                    if get(&field, "name").and_then(Value::as_str) == Some("url")
                        && let Some(field) = field.as_object_mut()
                    {
                        field.insert("value".into(), json!(url));
                    }
                    field
                })
                .collect();
            object.insert("fields".into(), Value::Array(fields));
            for event in WEBHOOK_EVENTS {
                if object.contains_key(event) {
                    object.insert(event.to_owned(), Value::Bool(true));
                }
            }
        }
        Ok(resource)
    }

    /// `webhookCall()`: one attempt (the arr sends its test event on every try), with the
    /// arr's own error messages on failure.
    async fn webhook_call(request: PendingRequest) -> Result<(), String> {
        let response = request.send().await.map_err(|error| error.to_string())?;
        if response.successful() {
            return Ok(());
        }
        let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
        let error = items(&body)
            .iter()
            .filter_map(|item| get(item, "errorMessage").and_then(Value::as_str))
            .filter(|message| !message.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Err(if error.is_empty() {
            format!("HTTP {}", response.status().as_u16())
        } else {
            error
        })
    }

    /// Radarr's `fetchMovie()`: the library movie, `None` when Radarr has no such id.
    pub async fn fetch_movie(&self, movie_id: i64) -> laravel::Result<Option<Value>> {
        match self.client().await?.get(format!("/movie/{movie_id}")).send().await {
            Ok(response) => Ok(Some(
                serde_json::from_slice(response.bytes())
                    .map(php::decoded_as_array)
                    .unwrap_or(Value::Null),
            )),
            Err(client::Error::Status(response)) if response.status().as_u16() == 404 => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// `fetchReleases()`: the releases the indexers offer for a library movie (Radarr) or series
    /// (Sonarr), the approved (unrejected) first; none when the Arr answers with an error.
    pub async fn fetch_releases(&self, content_id: i64) -> laravel::Result<Vec<Value>> {
        let key = if self.kind == Kind::Sonarr {
            "seriesId"
        } else {
            "movieId"
        };
        self.releases(vec![(key, content_id)]).await
    }

    /// Sonarr's `fetchEpisodeReleases()`: the releases for one episode of a library series.
    pub async fn fetch_episode_releases(&self, series_id: i64, episode_id: i64) -> laravel::Result<Vec<Value>> {
        self.releases(vec![("seriesId", series_id), ("episodeId", episode_id)])
            .await
    }

    async fn releases(&self, query: Vec<(&str, i64)>) -> laravel::Result<Vec<Value>> {
        let response = match self.client().await?.get("/release").query(query).send().await {
            Ok(response) => response,
            Err(client::Error::Status(_)) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let releases: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
        let mut releases: Vec<Value> = items(&releases)
            .iter()
            .map(|release| {
                let or = |key: &str, default: Value| get(release, key).cloned().unwrap_or(default);
                let rejections = or("rejections", json!([]));
                json!({
                    "guid": field(release, "guid"),
                    "title": or("title", json!("Unknown")),
                    "indexerId": field(release, "indexerId"),
                    "size": or("size", json!(0)),
                    "quality": release.pointer("/quality/quality/name").filter(|name| !name.is_null()).cloned().unwrap_or(json!("Unknown")),
                    "protocol": or("protocol", json!("unknown")),
                    "approved": empty(Some(&rejections)),
                    "rejections": rejections,
                })
            })
            .collect();
        // `sortByDesc('approved')`, stable
        releases.sort_by_key(|release| release["approved"] != json!(true));
        Ok(releases)
    }

    /// `triggerAutomaticSearch()` (through `safeCall()`): a `MoviesSearch` or `SeriesSearch` for a
    /// library title. Why not, when it fails.
    pub async fn trigger_automatic_search(&self, content_id: i64) -> Result<(), String> {
        let command = match self.kind {
            Kind::Radarr => json!({"name": "MoviesSearch", "movieIds": [content_id]}),
            Kind::Sonarr => json!({"name": "SeriesSearch", "seriesId": content_id}),
        };
        self.posted("/command", command, "trigger automatic search").await
    }

    /// `downloadRelease()` (through `safeCall()`): an interactive search's release sent to the
    /// download client, for a library movie or series (and one of its episodes).
    pub async fn download_release(
        &self,
        guid: &str,
        indexer_id: i64,
        content_id: i64,
        episode_id: Option<i64>,
    ) -> Result<(), String> {
        let mut body = json!({"guid": guid, "indexerId": indexer_id});
        match self.kind {
            Kind::Radarr => body["movieId"] = json!(content_id),
            Kind::Sonarr => {
                body["seriesId"] = json!(content_id);
                if let Some(episode_id) = episode_id {
                    body["episodeId"] = json!(episode_id);
                }
            }
        }
        self.posted("/release", body, "download release").await
    }

    async fn posted(&self, path: &str, body: Value, operation: &str) -> Result<(), String> {
        let sent = async {
            self.client().await?.post(path).json(body).send().await?;
            laravel::Result::Ok(())
        };
        sent.await.map_err(|error: laravel::Error| {
            tracing::warn!(
                integration_id = self.integration.id,
                "ArrService: {operation} failed: {error}"
            );
            error.to_string()
        })
    }

    /// Radarr's `deleteMovie()` (through `safeCall()`): the movie and its files removed, without
    /// an import exclusion so it can be added again. Whether it went.
    pub async fn delete_movie(&self, movie_id: i64) -> bool {
        let deleted = match self.client().await {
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
            self.client()
                .await?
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
                self.client()
                    .await?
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
            self.client()
                .await?
                .put("/episode/monitor")
                .json(json!({"episodeIds": [episode_id], "monitored": false}))
                .send()
                .await?;
            Ok(())
        };
        self.logged(unmonitored.await, "unmonitor episode")
    }

    /// Sonarr's `requestEpisode()` (through `safeCall()`): the series added with every season
    /// unmonitored when the library hasn't it, then the episode monitored and searched. A series
    /// just added hands the episode to `RequestArrEpisode`, as Sonarr indexes its episodes a
    /// moment later. The error's message on failure.
    pub async fn request_episode(
        &self,
        tvdb_id: i64,
        season: i64,
        episode: i64,
        quality_profile_id: Option<i64>,
        root_folder_path: Option<String>,
    ) -> Result<EpisodeRequested, String> {
        let requested = async {
            let lookup = Self::json(
                self.client()
                    .await?
                    .get("/series/lookup")
                    .query([("term", format!("tvdb:{tvdb_id}"))]),
            )
            .await?;
            let Some(series) = items(&lookup).into_iter().next() else {
                return Err(laravel::Error::msg("Series not found via TVDB lookup."));
            };
            let series_title = get(&series, "title").map_or_else(|| "Unknown".to_owned(), php::to_string);
            if let Some(series_id) = get(&series, "id").map(php::int).filter(|id| *id != 0) {
                return self
                    .monitor_and_search_episode(series_id, season, episode)
                    .await
                    .map(EpisodeRequested::Searched)
                    .map_err(laravel::Error::msg);
            }
            let seasons: Vec<Value> = items(&field(&series, "seasons"))
                .iter()
                .map(
                    |item| json!({ "seasonNumber": get(item, "seasonNumber").map_or(0, php::int), "monitored": false }),
                )
                .collect();
            let added = Self::json(self.client().await?.post("/series").json(json!({
                "tvdbId": tvdb_id,
                "title": field(&series, "title"),
                "titleSlug": field(&series, "titleSlug"),
                "qualityProfileId": quality_profile_id.or(self.integration.quality_profile_id.map(i64::from)),
                "rootFolderPath": root_folder_path.or_else(|| self.integration.root_folder_path.clone()),
                "monitored": true,
                "seasons": seasons,
                "addOptions": { "searchForMissingEpisodes": false },
            })))
            .await?;
            Ok(EpisodeRequested::SeriesAdded {
                series_id: get(&added, "id").map_or(0, php::int),
                title: series_title,
            })
        };
        requested.await.map_err(|error| {
            tracing::warn!(
                integration_id = self.integration.id,
                "ArrService: request episode S{season}E{episode} failed: {error}"
            );
            error.to_string()
        })
    }

    /// Sonarr's `monitorAndSearchEpisode()` (through `safeCall()`): the episode monitored and an
    /// `EpisodeSearch` sent, in one attempt. Its Sonarr id, or why not (one not indexed yet
    /// included, so `RequestArrEpisode` tries again).
    pub async fn monitor_and_search_episode(&self, series_id: i64, season: i64, episode: i64) -> Result<i64, String> {
        let searched = async {
            let Some(episode_id) = self.resolve_episode_id(series_id, season, episode).await? else {
                return Err(laravel::Error::msg(format!(
                    "Episode S{season}E{episode} not yet indexed."
                )));
            };
            self.client()
                .await?
                .put("/episode/monitor")
                .json(json!({"episodeIds": [episode_id], "monitored": true}))
                .send()
                .await?;
            self.client()
                .await?
                .post("/command")
                .json(json!({"name": "EpisodeSearch", "episodeIds": [episode_id]}))
                .send()
                .await?;
            Ok(episode_id)
        };
        searched.await.map_err(|error| {
            tracing::warn!(
                integration_id = self.integration.id,
                "ArrService: monitor and search episode S{season}E{episode} failed: {error}"
            );
            error.to_string()
        })
    }

    /// `resolveEpisodeId()`: the episode's Sonarr id, `None` when it isn't indexed. A series just
    /// added is asked five times, half a second apart, while Sonarr indexes it.
    pub async fn resolve_episode_id_retrying(
        &self,
        series_id: i64,
        season: i64,
        episode: i64,
        retry_if_empty: bool,
    ) -> laravel::Result<Option<i64>> {
        let attempts = if retry_if_empty { 5 } else { 1 };
        for attempt in 0..attempts {
            if attempt > 0 {
                laravel::task::sleep(500.milliseconds()).await;
            }
            if let Some(id) = self.resolve_episode_id(series_id, season, episode).await? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// `resolveEpisodeId()`, one attempt: the episode's Sonarr id, `None` when it isn't indexed.
    async fn resolve_episode_id(&self, series_id: i64, season: i64, episode: i64) -> laravel::Result<Option<i64>> {
        let response = self
            .client()
            .await?
            .get("/episode")
            .query([("seriesId", series_id), ("seasonNumber", season)])
            .send()
            .await;
        let Ok(response) = response else {
            return Ok(None);
        };
        let body: Value = serde_json::from_slice(response.bytes())
            .map(php::decoded_as_array)
            .unwrap_or(Value::Null);
        Ok(items(&body)
            .iter()
            .find(|item| get(item, "episodeNumber").is_some_and(|number| php::int(number) == episode))
            .and_then(|item| get(item, "id").map(php::int)))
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
        Ok(self.live_queue().await?.unwrap_or_default())
    }

    /// The download queue as the Download Queue polls it: `None` when the server answered
    /// with an error status (`ArrQueueMonitor::loadQueues()`'s pooled request).
    pub async fn live_queue(&self) -> laravel::Result<Option<Vec<Value>>> {
        let request = match self.kind {
            Kind::Radarr => self.base().await?.get("/queue").query([("includeMovie", "true")]),
            Kind::Sonarr => self
                .base()
                .await?
                .get("/queue")
                .query([("includeSeries", "true"), ("includeEpisode", "true")]),
        };
        let response = request.timeout(5.seconds()).send().await?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let body: Value = serde_json::from_slice(response.bytes())
            .map(php::decoded_as_array)
            .unwrap_or(Value::Null);
        Ok(Some(
            items(&field(&body, "records"))
                .iter()
                .map(|record| queue_record(record, self.kind))
                .collect(),
        ))
    }

    /// How many items the download queue holds (`/queue/status`'s `totalCount`), the cheap
    /// count the sidebar's badge shows: `None` when the server answered with an error status.
    pub async fn queue_count(&self) -> laravel::Result<Option<u64>> {
        let response = self
            .base()
            .await?
            .get("/queue/status")
            .timeout(5.seconds())
            .send()
            .await?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
        Ok(body.get("totalCount").and_then(Value::as_u64))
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
        "status": field(item, "status"),
        "certification": field(item, "certification"),
        "rating": rating,
        "existsInLibrary": get(item, "id").is_some(),
        "libraryId": library_id(item),
        "hasFile": item.get("hasFile") == Some(&Value::Bool(true)) || get(item, "movieFile").is_some(),
        "fileQuality": item.pointer("/movieFile/quality/quality/name").cloned().unwrap_or(Value::Null),
        "fileSize": field(&field(item, "movieFile"), "size"),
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
    let episode = get(record, "episode").map(|episode| {
        let number = |key: &str| format!("{:02}", get(episode, key).map_or(0, php::int));
        let label = format!("S{}E{}", number("seasonNumber"), number("episodeNumber"));
        match get(episode, "title").filter(|title| php::truthy(title)) {
            Some(title) => format!("{label} · {}", php::to_string(title)),
            None => label,
        }
    });
    json!({
        "id": field(record, "id"),
        "downloadId": field(record, "downloadId"),
        "externalId": field(&title, external_key),
        "title": get(&title, "title").or_else(|| get(record, "title")).cloned().unwrap_or(json!("Unknown")),
        "status": get(record, "status").cloned().unwrap_or(json!("unknown")),
        "progress": progress.clamp(0, 100),
        "size": size,
        "sizeLeft": size_left,
        "timeLeft": field(record, "timeleft"),
        "quality": quality,
        "protocol": field(record, "protocol"),
        "indexer": field(record, "indexer"),
        "episode": episode,
        "trackedDownloadState": field(record, "trackedDownloadState"),
        // Sonarr's, for matching a queued episode
        "seasonNumber": get(record, "episode").and_then(|episode| get(episode, "seasonNumber")).map_or(Value::Null, |number| json!(php::int(number))),
        "episodeNumber": get(record, "episode").and_then(|episode| get(episode, "episodeNumber")).map_or(Value::Null, |number| json!(php::int(number))),
    })
}
