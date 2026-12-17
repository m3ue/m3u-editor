//! Request Content (`RequestContent`, in the Media Servers cluster at
//! `/media-server-integrations/request-content`): the `ArrSearch` component's search across the
//! user's enabled Sonarr and Radarr servers and its requests (a movie, or a series' picked
//! seasons), as JSON routes the page calls, and the `ArrDiscover` rows TMDB fills before a
//! search (trending, popular and upcoming titles, marked when a server has them), whose titles
//! resolve to the servers' own lookups (`resolveDiscoverToArrResults()`). The servers' requests
//! are `crate::media::arr::Arr`'s.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::model::create;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::jobs::MonitorArrSearch;
use crate::media::arr::Arr;
use crate::media::tmdb::client::Client as TmdbClient;
use crate::models::{ArrIntegration, MediaRequest, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

const PATH: &str = "/media-server-integrations/request-content";

pub(super) fn routes(route: &mut Router) {
    route.get(PATH, show);
    route.get(&format!("{PATH}/search"), search);
    route.post(&format!("{PATH}/request"), request);
    route.get(&format!("{PATH}/discover"), discover);
    route.get(&format!("{PATH}/resolve"), resolve);
    route.get(&format!("{PATH}/genres"), genres);
    route.get(&format!("{PATH}/browse"), browse);
    route.get(&format!("{PATH}/providers"), providers);
    route.post(&format!("{PATH}/episodes"), episodes);
    route.post(&format!("{PATH}/releases"), releases);
    route.post(&format!("{PATH}/download"), download);
    route.post(&format!("{PATH}/automatic-search"), automatic_search);
    route.post(&format!("{PATH}/episode"), request_episode);
}

/// `canAccess()`.
fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

/// `getIntegrationsForSearchProperty()`: the user's enabled servers, by name.
async fn integrations(user: &User) -> laravel::Result<Vec<ArrIntegration>> {
    ArrIntegration::query()
        .filter(ArrIntegration::user_id.eq(user.id) & ArrIntegration::enabled.eq(true))
        .order_by(ArrIntegration::name.asc())
        .get()
        .await
}

/// Where a page may open a title's request sheet: these routes, when the user may request and
/// has a server to request on (Actor Filmography's `request-from-discover`).
pub(in crate::http::handlers::ui) async fn request_base(user: &User) -> laravel::Result<Option<String>> {
    if !user.has_permission("use_integrations") || integrations(user).await?.is_empty() {
        return Ok(None);
    }
    Ok(Some(PATH.to_owned()))
}

#[derive(Page)]
#[page("request-content/Index")]
pub struct Index {
    title: String,
    /// How many enabled servers the search covers.
    servers: usize,
    /// The Sonarr & Radarr page, to add one when there are none.
    servers_url: String,
    /// Whether TMDB is set up, so the page browses its titles before a search.
    tmdb: bool,
}

pub async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Index {
        title: lang::get("Request Content"),
        servers: integrations(&user).await?.len(),
        servers_url: "/media-server-integrations/arr".to_owned(),
        tmdb: tmdb().await?.is_some(),
    }
    .render())
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// A result: the lookup's title (`parseSearchResponse()`) and the server that found it.
#[derive(Serialize)]
pub struct SearchResult {
    #[serde(flatten)]
    item: Value,
    #[serde(rename = "integrationId")]
    integration_id: i64,
    #[serde(rename = "integrationName")]
    integration_name: String,
    #[serde(rename = "integrationType")]
    integration_type: String,
}

/// `search()`: every enabled server's lookup at once; a server that fails is skipped.
pub async fn search(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<SearchQuery>,
) -> laravel::Result<Json<Vec<SearchResult>>> {
    access(&user)?;
    Ok(Json(search_in(&integrations(&user).await?, &query).await))
}

/// The search over these servers.
pub(in crate::http::handlers::ui) async fn search_in(
    servers: &[ArrIntegration],
    query: &SearchQuery,
) -> Vec<SearchResult> {
    let term = query.q.trim().to_owned();
    if term.chars().count() < 2 {
        return Vec::new();
    }
    let found = futures_util::future::join_all(servers.iter().map(|integration| {
        let term = term.clone();
        async move {
            let items = match Arr::make(integration) {
                Ok(arr) => arr.search(&term).await,
                Err(error) => Err(error),
            };
            match items {
                Ok(items) => items,
                Err(error) => {
                    tracing::warn!(
                        integration_id = integration.id,
                        "ArrSearch: integration search failed: {error}"
                    );
                    Vec::new()
                }
            }
        }
    }))
    .await;
    servers
        .iter()
        .zip(found)
        .flat_map(|(integration, items)| {
            items.into_iter().map(|item| SearchResult {
                item,
                integration_id: integration.id,
                integration_name: integration.name.clone().unwrap_or_default(),
                integration_type: integration.r#type.clone().unwrap_or_default(),
            })
        })
        .collect()
}

#[laravel::input]
#[validate(anyone)]
pub struct RequestInput {
    #[validate(required)]
    integration_id: i64,
    /// The result as the search answered it.
    item: Map<String, Value>,
    /// A series' seasons to monitor; every other season is added unmonitored.
    #[serde(default)]
    seasons: Option<Vec<i64>>,
}

#[derive(Serialize)]
pub struct RequestOutcome {
    success: bool,
    message: String,
}

/// `request()` for a movie, `requestDetail()` for a series' picked seasons.
pub async fn request(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<RequestInput>,
) -> laravel::Result<Json<RequestOutcome>> {
    access(&user)?;
    Ok(Json(
        request_on(&integrations(&user).await?, &input, user.id, None).await?,
    ))
}

/// The request on one of these servers. A guest's Playlist Auth that isn't auto-approved
/// (`pending_for`) holds it for the owner's approval instead (`queueGuestRequest()`).
pub(in crate::http::handlers::ui) async fn request_on(
    servers: &[ArrIntegration],
    input: &RequestInput,
    user_id: i64,
    pending_for: Option<i64>,
) -> laravel::Result<RequestOutcome> {
    let Some(integration) = servers
        .iter()
        .find(|integration| integration.id == input.integration_id)
    else {
        return Err(laravel::abort(404));
    };
    let server = integration.name.clone().unwrap_or_default();
    let sonarr = integration.r#type.as_deref() == Some("sonarr");
    let item = &input.item;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Content")
        .to_owned();
    let field = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    let mut payload = Map::new();
    payload.insert("title".into(), field("title"));
    payload.insert("titleSlug".into(), field("titleSlug"));
    payload.insert("images".into(), item.get("images").cloned().unwrap_or(json!([])));
    payload.insert("qualityProfileId".into(), json!(integration.quality_profile_id));
    payload.insert("rootFolderPath".into(), json!(integration.root_folder_path));
    payload.insert("searchForMissingEpisodes".into(), json!(true));
    payload.insert("searchForMovie".into(), json!(true));
    let external_key = if sonarr { "tvdbId" } else { "tmdbId" };
    payload.insert(external_key.into(), field(external_key));
    let mut picked = 0;
    if sonarr && let Some(chosen) = &input.seasons {
        let seasons: Vec<Value> = item
            .get("seasons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|season| {
                let number = crate::support::json::int(season.get("seasonNumber").unwrap_or(&Value::Null));
                json!({ "seasonNumber": number, "monitored": chosen.contains(&number) })
            })
            .collect();
        picked = seasons
            .iter()
            .filter(|season| season["monitored"] == json!(true))
            .count();
        if picked == 0 {
            return Ok(RequestOutcome {
                success: false,
                message: lang::get("Please select at least one season to request."),
            });
        }
        payload.insert("seasons".into(), Value::Array(seasons));
    }
    if let Some(playlist_auth_id) = pending_for {
        return hold(integration, playlist_auth_id, &payload, sonarr).await;
    }
    let added = Arr::make(integration)?.add(&payload).await;
    // A movie's releases are checked once Radarr has had time to search
    let movie_id = added.as_ref().filter(|_| !sonarr).map_or(0, |movie| {
        crate::support::json::int(movie.get("id").unwrap_or(&Value::Null))
    });
    if movie_id != 0 {
        MonitorArrSearch {
            integration_id: integration.id,
            content_id: movie_id,
            content_title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Unknown")
                .to_owned(),
            user_id,
        }
        .dispatch()
        .delay(30.seconds())
        .await?;
    }
    Ok(match added {
        Some(_) if sonarr && input.seasons.is_some() => RequestOutcome {
            success: true,
            message: lang::trans(
                ":title has been added to :server and will begin searching for :count selected season(s).",
                &[("title", &title), ("server", &server), ("count", &picked)],
            ),
        },
        Some(_) => RequestOutcome {
            success: true,
            message: lang::trans(
                ":title has been added to :server and will search for releases.",
                &[("title", &title), ("server", &server)],
            ),
        },
        None => RequestOutcome {
            success: false,
            message: lang::get("Request Failed"),
        },
    })
}

/// `queueGuestRequest()`: a pending `media_requests` row the owner approves from the
/// Download Queue.
async fn hold(
    integration: &ArrIntegration,
    playlist_auth_id: i64,
    payload: &Map<String, Value>,
    sonarr: bool,
) -> laravel::Result<RequestOutcome> {
    let title = payload
        .get("title")
        .filter(|title| !title.is_null())
        .map_or_else(|| "Unknown".to_owned(), crate::support::json::to_string);
    let external_key = if sonarr { "tvdbId" } else { "tmdbId" };
    let external_id = payload
        .get(external_key)
        .filter(|id| !id.is_null())
        .map(crate::support::json::to_string)
        .unwrap_or_default();
    let now = crate::http::handlers::ui::resource::list::fresh_timestamp().await?;
    let created = create!(MediaRequest {
        playlist_auth_id: Some(playlist_auth_id),
        arr_integration_id: integration.id,
        title: title.clone(),
        external_id: Some(external_id),
        request_type: if sonarr { "series" } else { "movie" },
        payload: Value::Object(payload.clone()),
        status: "pending",
        requested_at: now,
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await;
    match created {
        Ok(_) => {
            crate::http::handlers::ui::nav_badges::refresh(integration.user_id).await;
            Ok(RequestOutcome {
                success: true,
                message: lang::trans(
                    ":title has been submitted and is awaiting admin approval.",
                    &[("title", &title)],
                ),
            })
        }
        Err(error) if laravel::db::is_unique_violation(&error) => Ok(RequestOutcome {
            success: false,
            message: lang::get("This title has already been requested."),
        }),
        Err(error) => Err(error),
    }
}

/// The TMDB client, when TMDB is set up (`TmdbService::isConfigured()`).
pub(in crate::http::handlers::ui) async fn tmdb() -> laravel::Result<Option<TmdbClient>> {
    let settings = GeneralSettings::load().await?;
    Ok(crate::media::on_demand::tmdb_config(&settings).map(TmdbClient::new))
}

/// A row of titles.
#[derive(Serialize)]
pub struct DiscoverRow {
    key: String,
    label: String,
    items: Vec<Value>,
}

/// `ArrDiscover::fetchDiscover()`: TMDB's trending, popular and upcoming titles, each marked
/// with whether a server has it (`existsInLibrary`) and has its files (`isDownloaded`).
pub async fn discover(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Vec<DiscoverRow>>> {
    access(&user)?;
    Ok(Json(discover_for(&integrations(&user).await?).await?))
}

/// The rows, marked against these servers' libraries.
pub(in crate::http::handlers::ui) async fn discover_for(
    servers: &[ArrIntegration],
) -> laravel::Result<Vec<DiscoverRow>> {
    let Some(client) = tmdb().await? else {
        return Ok(Vec::new());
    };
    let library = library_tmdb_ids(servers).await;
    let mut rows = Vec::new();
    for (key, label) in [
        ("trending", "Trending This Week"),
        ("popular_movies", "Popular Movies"),
        ("popular_tv", "Popular TV"),
        ("upcoming_movies", "Upcoming Movies"),
    ] {
        let items: Vec<Value> = client
            .discover_list(key)
            .await
            .into_iter()
            .map(|mut item| {
                let tmdb_id = item["tmdb_id"].as_i64().unwrap_or(0);
                item["existsInLibrary"] = json!(library.contains_key(&tmdb_id));
                item["isDownloaded"] = json!(library.get(&tmdb_id).copied().unwrap_or(false));
                item
            })
            .collect();
        if !items.is_empty() {
            rows.push(DiscoverRow {
                key: key.to_owned(),
                label: lang::get(label),
                items,
            });
        }
    }
    Ok(rows)
}

/// `loadLibraryTmdbIds()`: every server's library by TMDB id, each cached for 5 minutes
/// (`arr_library_tmdb_ids_{id}`); a title any server has downloaded counts as downloaded.
async fn library_tmdb_ids(servers: &[ArrIntegration]) -> BTreeMap<i64, bool> {
    let mut map: BTreeMap<i64, bool> = BTreeMap::new();
    for integration in servers {
        let key = format!("arr_library_tmdb_ids_{}", integration.id);
        let ids: BTreeMap<i64, bool> = match crate::support::php_cache::get(&key).await {
            Some(Value::Object(cached)) => cached
                .iter()
                .filter_map(|(id, downloaded)| Some((id.parse().ok()?, downloaded == &Value::Bool(true))))
                .collect(),
            _ => {
                let ids = match Arr::make(integration) {
                    Ok(arr) => arr.library_tmdb_ids().await,
                    Err(_) => BTreeMap::new(),
                };
                let cached: Map<String, Value> = ids
                    .iter()
                    .map(|(id, downloaded)| (id.to_string(), json!(downloaded)))
                    .collect();
                crate::support::php_cache::put(&key, &Value::Object(cached), 300).await;
                ids
            }
        };
        for (id, downloaded) in ids {
            let entry = map.entry(id).or_insert(false);
            *entry = *entry || downloaded;
        }
    }
    map
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct ResolveQuery {
    tmdb_id: i64,
    media_type: String,
    #[serde(default)]
    title: Option<String>,
}

/// `resolveDiscoverToArrResults()`: a TMDB title as each matching server's lookup finds it. A
/// movie by `tmdb:` lookup on each Radarr, a series by its TVDB id (`tvdb:`) on each Sonarr,
/// either falling back to a title search checked by id (or exact title).
pub async fn resolve(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ResolveQuery>,
) -> laravel::Result<Json<Vec<SearchResult>>> {
    access(&user)?;
    Ok(Json(resolve_in(&integrations(&user).await?, &query).await?))
}

/// The title as these servers' lookups find it.
pub(in crate::http::handlers::ui) async fn resolve_in(
    servers: &[ArrIntegration],
    query: &ResolveQuery,
) -> laravel::Result<Vec<SearchResult>> {
    let movie = query.media_type == "movie";
    let wanted = if movie { "radarr" } else { "sonarr" };
    let servers: Vec<&ArrIntegration> = servers
        .iter()
        .filter(|integration| integration.r#type.as_deref() == Some(wanted))
        .collect();
    if servers.is_empty() {
        return Ok(Vec::new());
    }
    let title = query.title.as_deref().filter(|title| !title.is_empty());
    let tvdb_id = if movie {
        None
    } else {
        match tmdb().await? {
            Some(client) => client.tv_tvdb_id(query.tmdb_id).await,
            None => None,
        }
    };
    let id_of = |item: &Value, key: &str| item.get(key).map(crate::support::json::int).unwrap_or(0);
    let same_title = |item: &Value| {
        title.is_some_and(|title| {
            item.get("title")
                .and_then(Value::as_str)
                .is_some_and(|found| found.to_lowercase() == title.to_lowercase())
        })
    };

    let mut candidates = Vec::new();
    for integration in servers {
        let Ok(arr) = Arr::make(integration) else { continue };
        let exact = if movie {
            Some(format!("tmdb:{}", query.tmdb_id))
        } else {
            tvdb_id.map(|id| format!("tvdb:{id}"))
        };
        let mut found = None;
        if let Some(term) = exact {
            found = arr.search(&term).await.unwrap_or_default().into_iter().next();
        }
        if found.is_none()
            && let Some(title) = title
        {
            let items = arr.search(title).await.unwrap_or_default();
            found = if movie {
                let single = (items.len() == 1).then(|| items[0].clone());
                items
                    .iter()
                    .find(|item| id_of(item, "tmdbId") == query.tmdb_id)
                    .or_else(|| items.iter().find(|item| same_title(item)))
                    .cloned()
                    .or(single)
            } else if let Some(tvdb_id) = tvdb_id {
                items
                    .iter()
                    .find(|item| id_of(item, "tvdbId") == tvdb_id)
                    .or_else(|| items.iter().find(|item| same_title(item)))
                    .cloned()
            } else {
                (items.len() == 1).then(|| items[0].clone())
            };
        }
        if let Some(mut item) = found {
            if !movie && let Value::Object(map) = &mut item {
                map.insert("resolvedTmdbId".into(), json!(query.tmdb_id));
            }
            candidates.push(SearchResult {
                item,
                integration_id: integration.id,
                integration_name: integration.name.clone().unwrap_or_default(),
                integration_type: wanted.to_owned(),
            });
        }
    }
    Ok(candidates)
}

// The detail sheet's server actions (`ArrSearch`'s detail panel): a series' episodes and the
// picked one requested, an interactive search's releases and the picked one downloaded, and
// an automatic search.

#[laravel::input]
#[validate(anyone)]
pub struct DetailInput {
    #[validate(required)]
    integration_id: i64,
    /// The result as the search answered it.
    item: Map<String, Value>,
    /// An episode, for its releases or its request.
    #[serde(default)]
    season: Option<i64>,
    #[serde(default)]
    episode: Option<i64>,
    /// A movie not in Radarr yet is added unsearched first (`addForInteractiveSearch()`).
    #[serde(default)]
    add: bool,
}

/// A detail action's answer: whether it worked, and the toast to show.
#[derive(Serialize)]
pub struct DetailOutcome {
    success: bool,
    title: String,
    message: Option<String>,
}

impl DetailOutcome {
    fn ok(title: &str, message: Option<String>) -> Json<Self> {
        Json(Self {
            success: true,
            title: lang::get(title),
            message,
        })
    }

    fn failed(title: &str, message: impl Into<String>) -> Json<Self> {
        Json(Self {
            success: false,
            title: lang::get(title),
            message: Some(message.into()),
        })
    }
}

/// The user's server the action names (404 when it isn't theirs).
async fn detail_server(user: &User, input: &DetailInput) -> laravel::Result<ArrIntegration> {
    access(user)?;
    integrations(user)
        .await?
        .into_iter()
        .find(|integration| integration.id == input.integration_id)
        .or_abort(404)
}

fn item_int(item: &Map<String, Value>, key: &str) -> i64 {
    item.get(key).map_or(0, crate::support::json::int)
}

fn item_title(item: &Map<String, Value>, default: &str) -> String {
    item.get("title").and_then(Value::as_str).unwrap_or(default).to_owned()
}

/// `resolveLibraryId()`: the result's library id, else the server's own lookup by its TVDB or
/// TMDB id.
async fn library_id(arr: &Arr<'_>, integration: &ArrIntegration, item: &Map<String, Value>) -> Option<i64> {
    let cached = item_int(item, "libraryId");
    if cached != 0 {
        return Some(cached);
    }
    let external = item_int(item, if integration.is_sonarr() { "tvdbId" } else { "tmdbId" });
    if external == 0 {
        return None;
    }
    arr.check_exists(external).await.ok().flatten().map(|exists| exists.id)
}

#[derive(Serialize)]
pub struct EpisodeList {
    episodes: Vec<crate::media::tvmaze::Episode>,
    /// Which of a library series' episodes have their file, `"season:episode"` keyed.
    downloaded: Vec<String>,
}

/// `loadDetailEpisodes()`: a series' episodes from TVMaze, with those Sonarr has.
pub async fn episodes(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<DetailInput>,
) -> laravel::Result<Json<EpisodeList>> {
    let integration = detail_server(&user, &input).await?;
    let tvdb_id = item_int(&input.item, "tvdbId");
    if !integration.is_sonarr() || tvdb_id == 0 {
        return Ok(Json(EpisodeList {
            episodes: Vec::new(),
            downloaded: Vec::new(),
        }));
    }
    let episodes = crate::media::tvmaze::episodes_by_tvdb_id(tvdb_id)
        .await
        .unwrap_or_default();
    let mut downloaded = Vec::new();
    let library = item_int(&input.item, "libraryId");
    if library != 0
        && let Ok(status) = Arr::make(&integration)?.episode_status(library).await
    {
        for (season, numbers) in status {
            downloaded.extend(
                numbers
                    .into_iter()
                    .filter(|(_, has)| *has)
                    .map(|(number, _)| format!("{season}:{number}")),
            );
        }
    }
    Ok(Json(EpisodeList { episodes, downloaded }))
}

#[derive(Serialize)]
pub struct ReleaseList {
    success: bool,
    title: Option<String>,
    message: Option<String>,
    releases: Vec<Value>,
    /// The title's library id (a movie or series just added has one now).
    library_id: Option<i64>,
    /// The episode the releases are for, and its label (`S01E05`).
    episode_id: Option<i64>,
    label: Option<String>,
}

impl ReleaseList {
    fn failed(title: &str, message: &str, library_id: Option<i64>) -> Json<Self> {
        Json(Self {
            success: false,
            title: Some(lang::get(title)),
            message: Some(lang::get(message)),
            releases: Vec::new(),
            library_id,
            episode_id: None,
            label: None,
        })
    }
}

/// `loadDetailReleases()` (with `addForInteractiveSearch()` first when asked) and
/// `loadEpisodeReleases()`: an interactive search's releases for the title or one episode.
pub async fn releases(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<DetailInput>,
) -> laravel::Result<Json<ReleaseList>> {
    let integration = detail_server(&user, &input).await?;
    let arr = Arr::make(&integration)?;
    let item = &input.item;
    if let (Some(season), Some(episode)) = (input.season, input.episode) {
        return episode_releases(&arr, &integration, item, season, episode).await;
    }
    if input.add && integration.is_radarr() && item_int(item, "libraryId") == 0 {
        let mut payload = Map::new();
        for key in ["tmdbId", "title", "titleSlug", "images"] {
            payload.insert(key.into(), item.get(key).cloned().unwrap_or(Value::Null));
        }
        payload.insert("minimumAvailability".into(), json!("released"));
        payload.insert("searchForMovie".into(), json!(false));
        if arr.add(&payload).await.is_none() {
            return Ok(ReleaseList::failed("Failed to Add Movie", "Unknown error", None));
        }
    }
    let Some(library_id) = library_id(&arr, &integration, item).await else {
        return Ok(ReleaseList::failed(
            "Not in Library",
            "Add this title to the library first to perform an interactive search.",
            None,
        ));
    };
    Ok(match arr.fetch_releases(library_id).await {
        Ok(releases) => Json(ReleaseList {
            success: true,
            title: None,
            message: None,
            releases,
            library_id: Some(library_id),
            episode_id: None,
            label: None,
        }),
        Err(_) => ReleaseList::failed(
            "Search Failed",
            "Could not fetch releases from the indexer.",
            Some(library_id),
        ),
    })
}

/// `loadEpisodeReleases()`: the series added unmonitored and unsearched when Sonarr hasn't it,
/// then the episode's releases.
async fn episode_releases(
    arr: &Arr<'_>,
    integration: &ArrIntegration,
    item: &Map<String, Value>,
    season: i64,
    episode: i64,
) -> laravel::Result<Json<ReleaseList>> {
    let tvdb_id = item_int(item, "tvdbId");
    if !integration.is_sonarr() || tvdb_id == 0 {
        return Ok(ReleaseList::failed("Search Failed", "Unknown error", None));
    }
    let mut just_added = false;
    let mut library = library_id(arr, integration, item).await;
    if library.is_none() {
        let seasons: Vec<Value> = item
            .get("seasons")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|season| json!({"seasonNumber": item_int_of(season, "seasonNumber"), "monitored": false}))
            .collect();
        let mut payload = Map::new();
        payload.insert("tvdbId".into(), json!(tvdb_id));
        payload.insert("title".into(), item.get("title").cloned().unwrap_or(Value::Null));
        payload.insert(
            "titleSlug".into(),
            item.get("titleSlug").cloned().unwrap_or(Value::Null),
        );
        payload.insert("seasons".into(), Value::Array(seasons));
        payload.insert("searchForMissingEpisodes".into(), json!(false));
        let Some(added) = arr.add(&payload).await else {
            return Ok(ReleaseList::failed("Failed to Add Series", "Unknown error", None));
        };
        library = Some(item_int_of(&added, "id")).filter(|id| *id != 0);
        just_added = true;
    }
    let Some(series_id) = library else {
        return Ok(ReleaseList::failed(
            "Could Not Add Series",
            "Unable to resolve the series in Sonarr.",
            None,
        ));
    };
    let found = async {
        let Some(episode_id) = arr
            .resolve_episode_id_retrying(series_id, season, episode, just_added)
            .await?
        else {
            return laravel::Result::Ok(ReleaseList::failed(
                "Episode Not Ready",
                "Sonarr is still indexing the series. Please try again in a moment.",
                Some(series_id),
            ));
        };
        let releases = arr.fetch_episode_releases(series_id, episode_id).await?;
        laravel::Result::Ok(Json(ReleaseList {
            success: true,
            title: None,
            message: None,
            releases,
            library_id: Some(series_id),
            episode_id: Some(episode_id),
            label: Some(format!("S{season:02}E{episode:02}")),
        }))
    };
    Ok(found.await.unwrap_or_else(|_: laravel::Error| {
        ReleaseList::failed(
            "Search Failed",
            "Could not fetch episode releases from the indexer.",
            Some(series_id),
        )
    }))
}

fn item_int_of(value: &Value, key: &str) -> i64 {
    value.get(key).map_or(0, crate::support::json::int)
}

#[laravel::input]
#[validate(anyone)]
pub struct DownloadInput {
    #[validate(required)]
    integration_id: i64,
    #[validate(required)]
    library_id: i64,
    #[validate(required)]
    guid: String,
    #[validate(required)]
    indexer_id: i64,
    #[serde(default)]
    episode_id: Option<i64>,
}

/// `downloadDetailRelease()`: the picked release sent to the download client.
pub async fn download(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<DownloadInput>,
) -> laravel::Result<Json<DetailOutcome>> {
    access(&user)?;
    let integration = integrations(&user)
        .await?
        .into_iter()
        .find(|integration| integration.id == input.integration_id)
        .or_abort(404)?;
    let sent = Arr::make(&integration)?
        .download_release(&input.guid, input.indexer_id, input.library_id, input.episode_id)
        .await;
    Ok(match sent {
        Ok(()) => DetailOutcome::ok(
            "Download Started",
            Some(lang::get("The release has been sent to your download client.")),
        ),
        Err(error) => DetailOutcome::failed("Download Failed", error),
    })
}

/// `triggerAutomaticSearch()`: the server searches for the library title itself, and a movie's
/// releases are checked half a minute on.
pub async fn automatic_search(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<DetailInput>,
) -> laravel::Result<Json<DetailOutcome>> {
    let integration = detail_server(&user, &input).await?;
    let arr = Arr::make(&integration)?;
    let Some(library_id) = library_id(&arr, &integration, &input.item).await else {
        return Ok(DetailOutcome::failed(
            "Not in Library",
            lang::get("This title must be added to the library before triggering a search."),
        ));
    };
    if let Err(error) = arr.trigger_automatic_search(library_id).await {
        return Ok(DetailOutcome::failed("Search Failed", error));
    }
    if integration.is_radarr() {
        MonitorArrSearch {
            integration_id: integration.id,
            content_id: library_id,
            content_title: item_title(&input.item, "Unknown"),
            user_id: user.id,
        }
        .dispatch()
        .delay(30.seconds())
        .await?;
    }
    Ok(DetailOutcome::ok(
        "Search Triggered",
        Some(lang::trans(
            "Sonarr/Radarr is now searching for releases of :title.",
            &[("title", &item_title(&input.item, "this title"))],
        )),
    ))
}

/// `requestEpisode()`: one episode monitored and searched, the series added first (all its
/// seasons unmonitored) when Sonarr hasn't it, which `RequestArrEpisode` finishes once indexed.
pub async fn request_episode(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<DetailInput>,
) -> laravel::Result<Json<DetailOutcome>> {
    let integration = detail_server(&user, &input).await?;
    let tvdb_id = item_int(&input.item, "tvdbId");
    let (Some(season), Some(episode)) = (input.season, input.episode) else {
        return Ok(DetailOutcome::failed("Request Failed", lang::get("Unknown error")));
    };
    if !integration.is_sonarr() || tvdb_id == 0 {
        return Ok(DetailOutcome::failed("Request Failed", lang::get("Unknown error")));
    }
    let title = item_title(&input.item, "the show");
    let (s, e) = (format!("{season:02}"), format!("{episode:02}"));
    let requested = Arr::make(&integration)?
        .request_episode(
            tvdb_id,
            season,
            episode,
            integration.quality_profile_id.map(i64::from),
            integration.root_folder_path.clone(),
        )
        .await;
    Ok(match requested {
        Ok(crate::media::arr::EpisodeRequested::SeriesAdded {
            series_id,
            title: show_title,
        }) => {
            crate::jobs::RequestArrEpisode {
                integration_id: integration.id,
                sonarr_series_id: series_id,
                season_number: season,
                episode_number: episode,
                user_id: user.id,
                show_title,
            }
            .dispatch()
            .await?;
            DetailOutcome::ok(
                "Series Added - Episode Queued",
                Some(lang::trans(
                    "\":title\" was added to Sonarr. S:s E:e will be queued for download once indexing completes.",
                    &[("title", &title), ("s", &s), ("e", &e)],
                )),
            )
        }
        Ok(crate::media::arr::EpisodeRequested::Searched(_)) => DetailOutcome::ok(
            "Episode Requested",
            Some(lang::trans(
                "S:s E:e of \":title\" has been queued for download.",
                &[("s", &s), ("e", &e), ("title", &title)],
            )),
        ),
        Err(error) => DetailOutcome::failed("Request Failed", error),
    })
}

// Browse by Genre (`ArrDiscover`'s genre chips and filters): TMDB's discover over the picked
// genres of one kind, a page at a time, each title marked against the servers' libraries.

#[derive(Serialize)]
pub struct Choice {
    id: i64,
    name: String,
}

fn choices(list: Vec<(i64, String)>) -> Vec<Choice> {
    list.into_iter().map(|(id, name)| Choice { id, name }).collect()
}

#[derive(Serialize)]
pub struct Genres {
    movie: Vec<Choice>,
    tv: Vec<Choice>,
}

/// `getMovieGenres()` and `getTvGenres()`: the chips to browse by; none without TMDB.
pub async fn genres(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<Genres>> {
    access(&user)?;
    let Some(client) = tmdb().await? else {
        return Ok(Json(Genres {
            movie: Vec::new(),
            tv: Vec::new(),
        }));
    };
    Ok(Json(Genres {
        movie: choices(client.genres("movie").await),
        tv: choices(client.genres("tv").await),
    }))
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct BrowseQuery {
    /// `movie` or `tv`.
    #[serde(default)]
    r#type: String,
    /// The picked genre ids, comma separated.
    #[serde(default)]
    genres: String,
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    year_from: Option<i64>,
    #[serde(default)]
    year_to: Option<i64>,
    #[serde(default)]
    min_rating: Option<f64>,
    #[serde(default)]
    min_votes: Option<i64>,
    #[serde(default)]
    min_runtime: Option<i64>,
    #[serde(default)]
    max_runtime: Option<i64>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    region: Option<String>,
    /// Streaming service ids, comma separated.
    #[serde(default)]
    providers: Option<String>,
    /// TMDB's series statuses, comma separated.
    #[serde(default)]
    statuses: Option<String>,
}

#[derive(Serialize)]
pub struct BrowsePage {
    results: Vec<Value>,
    total_pages: i64,
    /// The region's streaming services, to filter by.
    providers: Vec<Choice>,
}

/// Comma separated ids, as TMDB's OR list (`a|b`).
fn any_of(list: Option<&str>) -> Option<String> {
    let ids: Vec<&str> = list?.split(',').map(str::trim).filter(|id| !id.is_empty()).collect();
    (!ids.is_empty()).then(|| ids.join("|"))
}

/// `buildFilterParams()`: the discover filters the browse form set.
fn filter_params(query: &BrowseQuery, tv: bool) -> Vec<(&'static str, String)> {
    let mut params = Vec::new();
    let sort = match query.sort.as_deref().unwrap_or("popularity") {
        "rating" => "vote_average.desc",
        "votes" => "vote_count.desc",
        "newest" if tv => "first_air_date.desc",
        "newest" => "primary_release_date.desc",
        "oldest" if tv => "first_air_date.asc",
        "oldest" => "primary_release_date.asc",
        "revenue" => "revenue.desc",
        _ => "popularity.desc",
    };
    params.push(("sort_by", sort.to_owned()));
    let (from, to) = if tv {
        ("first_air_date.gte", "first_air_date.lte")
    } else {
        ("primary_release_date.gte", "primary_release_date.lte")
    };
    if let Some(year) = query.year_from.filter(|year| *year > 0) {
        params.push((from, format!("{year}-01-01")));
    }
    if let Some(year) = query.year_to.filter(|year| *year > 0) {
        params.push((to, format!("{year}-12-31")));
    }
    let min_rating = query.min_rating.unwrap_or(0.0);
    if min_rating > 0.0 {
        params.push(("vote_average.gte", min_rating.to_string()));
    }
    // A rating floor needs a few votes behind it, or obscure titles rated 10 by one voter lead
    let votes = query
        .min_votes
        .filter(|votes| *votes > 0)
        .unwrap_or(if min_rating > 0.0 { 50 } else { 0 });
    if votes > 0 {
        params.push(("vote_count.gte", votes.to_string()));
    }
    if let Some(runtime) = query.min_runtime.filter(|runtime| *runtime > 0) {
        params.push(("with_runtime.gte", runtime.to_string()));
    }
    if let Some(runtime) = query.max_runtime.filter(|runtime| *runtime > 0) {
        params.push(("with_runtime.lte", runtime.to_string()));
    }
    if let Some(language) = query.language.as_deref().filter(|language| !language.is_empty()) {
        params.push(("with_original_language", language.to_owned()));
    }
    if let Some(providers) = any_of(query.providers.as_deref()) {
        params.push(("with_watch_providers", providers));
        params.push(("watch_region", region(query)));
    }
    if tv && let Some(statuses) = any_of(query.statuses.as_deref()) {
        params.push(("with_status", statuses));
    }
    params
}

fn region(query: &BrowseQuery) -> String {
    query
        .region
        .clone()
        .filter(|region| !region.is_empty())
        .unwrap_or_else(|| "US".to_owned())
}

/// The streaming services of a kind in a region, for the browse filters before they apply.
pub async fn providers(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    access(&user)?;
    let Some(client) = tmdb().await? else {
        return Ok(Json(Vec::new()));
    };
    let kind = if query.r#type == "tv" { "tv" } else { "movie" };
    Ok(Json(choices(client.watch_providers(kind, &region(&query)).await)))
}

/// `fetchBrowseResults()`: a page of the picked genres' titles (any of them, or every title of
/// the kind when none is picked), marked against the servers' libraries, with the region's
/// streaming services.
pub async fn browse(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Json<BrowsePage>> {
    access(&user)?;
    let empty = || {
        Json(BrowsePage {
            results: Vec::new(),
            total_pages: 0,
            providers: Vec::new(),
        })
    };
    let Some(client) = tmdb().await? else {
        return Ok(empty());
    };
    let tv = query.r#type == "tv";
    let kind = if tv { "tv" } else { "movie" };
    let genres: Vec<&str> = query
        .genres
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();
    // Without a genre, the kind's titles by the filters alone
    let mut params = vec![("page", query.page.unwrap_or(1).max(1).to_string())];
    if !genres.is_empty() {
        params.push(("with_genres", genres.join(",")));
    }
    params.extend(filter_params(&query, tv));
    let (results, total_pages) = client.discover_page(kind, &params).await;
    let library = library_tmdb_ids(&integrations(&user).await?).await;
    let results = results
        .into_iter()
        .map(|mut item| {
            let tmdb_id = item["tmdb_id"].as_i64().unwrap_or(0);
            item["existsInLibrary"] = json!(library.contains_key(&tmdb_id));
            item["isDownloaded"] = json!(library.get(&tmdb_id).copied().unwrap_or(false));
            item
        })
        .collect();
    Ok(Json(BrowsePage {
        results,
        total_pages,
        providers: choices(client.watch_providers(kind, &region(&query)).await),
    }))
}
