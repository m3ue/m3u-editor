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
        title: lang::get("Search & Request Movies / TV Shows"),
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
        Ok(_) => Ok(RequestOutcome {
            success: true,
            message: lang::trans(
                ":title has been submitted and is awaiting admin approval.",
                &[("title", &title)],
            ),
        }),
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
