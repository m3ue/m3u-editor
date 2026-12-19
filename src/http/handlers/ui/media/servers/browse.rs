//! An AIOStreams server's Browse Catalog page (`ViewAioStreamsCatalog`, over the
//! `AioStreamsBrowse` and `AioStreamsCatalogRow` components): its catalogs as rows that load
//! as they scroll into view, the search across its searchable catalogs, a title's details
//! with its seasons and episodes, and "Add to Library" for a title, its picked episodes or a
//! selection of titles, the source picker, whose releases play in the in-app player, and
//! Continue Watching, the titles started from it.

use std::collections::HashSet;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::invalid;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::aio::{notify, profile_options};
use super::{PATH, find};
use crate::http::handlers::ui::player::aiostreams_viewer;
use crate::http::handlers::ui::resource::toast;
use crate::jobs::{
    AIOSTREAMS_ADD_MAX_ITEMS, AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON, AddAioStreamsItemsToLibrary,
};
use crate::media::aiostreams::{AioStreams, get};
use crate::media::aiostreams_library::Library;
use crate::models::{User, ViewerWatchProgress};
use crate::player::{AioWatch, PlayerItem};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_cache};
use crate::xtream::aiostreams::{live_playback_url, path_extension};
use crate::xtream::features::Integration;

/// How long a catalog page is kept (`AioStreamsCatalogRow::fetchPage()`).
const ROW_SECONDS: i64 = 5 * 60;
/// How long a title's episode list (and its details, for adding it) are kept.
const DETAIL_SECONDS: i64 = 10 * 60;

#[derive(Page)]
#[page("media-server-integrations/Browse")]
pub struct Browse {
    server: BrowseServer,
    catalogs: Vec<BrowseCatalog>,
    /// The user's match profiles, for "Add to Library" (none skips the profile question).
    profiles: Vec<(String, String)>,
    /// `AddAioStreamsItemsToLibrary::MAX_ITEMS`.
    max_items: i64,
    /// `AddAioStreamsItemsToLibrary::MAX_SERIES_WITH_LATEST_SEASON`.
    max_series_with_latest_season: i64,
    /// The titles started and not finished, latest first (`getContinueWatchingProperty()`).
    continue_watching: Vec<ContinueWatching>,
}

/// A title started from the catalog (an AIOStreams progress row), to pick up again.
#[typescript]
#[derive(Serialize)]
pub struct ContinueWatching {
    id: i64,
    /// The title's Stremio id and type, which its releases are looked up by.
    aio_item_id: String,
    r#type: String,
    title: String,
    episode_title: Option<String>,
    season: Option<i64>,
    episode: Option<i64>,
    /// The backdrop, else the thumbnail.
    image: Option<String>,
    year: Option<String>,
    rating: Option<String>,
    /// "1h 52m".
    duration: Option<String>,
    percent: i64,
}

/// `getContinueWatchingProperty()`: the viewer's unfinished titles of this integration, at
/// least 30 seconds in, the 12 watched last.
async fn continue_watching(integration: &Integration) -> laravel::Result<Vec<ContinueWatching>> {
    let Some(viewer) = aiostreams_viewer(integration.id).await? else {
        return Ok(Vec::new());
    };
    let rows = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                & ViewerWatchProgress::content_type.eq("aiostreams")
                & ViewerWatchProgress::aio_integration_id.eq(integration.id as i32)
                & ViewerWatchProgress::completed.eq(false)
                & ViewerWatchProgress::position_seconds.ge(30),
        )
        .order_by(ViewerWatchProgress::last_watched_at.desc())
        .limit(12)
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let aio_item_id = row.aio_item_id.clone().filter(|id| !id.is_empty())?;
            let duration = row.duration_seconds.filter(|seconds| *seconds > 0).map(i64::from);
            let filled = |value: Option<String>| value.filter(|value| !value.is_empty());
            Some(ContinueWatching {
                id: row.id,
                aio_item_id,
                r#type: if row.season_number.is_some() { "series" } else { "movie" }.to_owned(),
                title: filled(row.title.clone()).unwrap_or_else(|| lang::get("Unknown")),
                episode_title: filled(row.episode_title.clone()),
                season: row.season_number.map(i64::from),
                episode: row.episode_number.map(i64::from),
                image: filled(row.backdrop_url.clone()).or_else(|| filled(row.thumbnail_url.clone())),
                year: filled(row.year.clone()),
                rating: filled(row.rating.clone()),
                duration: duration.map(|seconds| match (seconds / 3600, (seconds % 3600) / 60) {
                    (0, minutes) => format!("{minutes}m"),
                    (hours, minutes) => format!("{hours}h {minutes}m"),
                }),
                percent: duration.map_or(0, |total| (i64::from(row.position_seconds) * 100 / total).min(100)),
            })
        })
        .collect())
}

#[typescript]
#[derive(Serialize)]
pub struct BrowseServer {
    id: i64,
    name: String,
    edit_url: String,
}

/// One of the integration's enabled catalogs.
#[typescript]
#[derive(Serialize, Clone)]
pub struct BrowseCatalog {
    id: String,
    kind: String,
    name: String,
    searchable: bool,
}

/// A page of a catalog row: its titles, or none when the fetch failed.
#[typescript]
#[derive(Serialize)]
pub struct CatalogPage {
    items: Option<Vec<Value>>,
}

/// A title's releases to pick from (`playStream()`'s `streamChoices`), or why there are none.
#[typescript]
#[derive(Serialize)]
pub struct TitleStreams {
    streams: Vec<BrowseStream>,
    /// Why nothing can be picked: the episode hasn't aired, or the lookup failed or found none.
    message: Option<String>,
}

/// A release (a Stremio stream): its addon's name and details, and the player item it opens,
/// whose URL is a signed live proxy token rather than the resolved URL.
#[typescript]
#[derive(Serialize)]
pub struct BrowseStream {
    name: String,
    details: Option<String>,
    item: PlayerItem,
}

/// A title's details (`loadDetail()`): its Stremio meta without the episode list, and for a
/// series its season numbers and the first season's episodes. No meta when it failed to load.
#[typescript]
#[derive(Serialize)]
pub struct TitleDetail {
    meta: Option<Value>,
    seasons: Vec<i64>,
    season: Option<i64>,
    episodes: Vec<BrowseEpisode>,
}

/// An episode (`normalizeEpisodeVideo()`), with whether it has aired.
#[typescript]
#[derive(Serialize)]
pub struct BrowseEpisode {
    episode: i64,
    title: Option<String>,
    overview: Option<String>,
    thumbnail: Option<String>,
    /// "Mar 4, 2026".
    released: Option<String>,
    aired: bool,
}

/// The AIOStreams integration the user may browse.
async fn integration(user: &User, id: i64) -> laravel::Result<Integration> {
    let server = find(user, id).await?;
    laravel::abort_if(server.kind != "aiostreams", 404)?;
    Integration::query()
        .filter(Integration::id.eq(server.id))
        .first()
        .await?
        .or_abort(404)
}

/// `enabledCatalogs()`: every catalog, or only the picked ones, of one type or all.
pub(in crate::http::handlers::ui) fn enabled_catalogs(
    integration: &Integration,
    kind: Option<&str>,
) -> Vec<BrowseCatalog> {
    let catalogs = match integration.aiostreams_catalogs.as_ref() {
        Some(Value::Array(catalogs)) => catalogs.clone(),
        Some(Value::Object(catalogs)) => catalogs.values().cloned().collect(),
        _ => Vec::new(),
    };
    let selected: Option<HashSet<String>> = (!integration.aiostreams_enable_all_catalogs.unwrap_or(false)).then(|| {
        match integration.aiostreams_selected_catalog_ids.as_ref() {
            Some(Value::Array(ids)) => ids.iter().map(php::to_string).collect(),
            Some(Value::Object(ids)) => ids.values().map(php::to_string).collect(),
            _ => HashSet::new(),
        }
    });
    catalogs
        .iter()
        .filter(|catalog| catalog.is_object())
        .map(|catalog| BrowseCatalog {
            id: php::to_string(&catalog["id"]),
            kind: php::to_string(&catalog["type"]),
            name: php::to_string(&catalog["name"]),
            searchable: catalog.get("searchable").is_some_and(php::truthy),
        })
        // `aiostreamsCatalogKey()`
        .filter(|catalog| {
            selected
                .as_ref()
                .is_none_or(|ids| ids.contains(&format!("{}_{}", catalog.id, catalog.kind)))
        })
        .filter(|catalog| kind.is_none_or(|kind| kind == "all" || catalog.kind == kind))
        .collect()
}

pub async fn show(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<laravel::inertia::Page> {
    let integration = integration(&user, id).await?;
    Ok(Browse {
        server: BrowseServer {
            id: integration.id,
            name: integration.name.clone().unwrap_or_default(),
            edit_url: format!("{PATH}/{}/edit", integration.id),
        },
        catalogs: enabled_catalogs(&integration, None),
        profiles: profile_options(&user).await?,
        max_items: AIOSTREAMS_ADD_MAX_ITEMS as i64,
        max_series_with_latest_season: AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON as i64,
        continue_watching: continue_watching(&integration).await?,
    }
    .render())
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct RowQuery {
    r#type: String,
    id: String,
    #[serde(default)]
    skip: i64,
}

/// A page of a catalog row (`AioStreamsCatalogRow::fetchPage()`), cached per offset. Only the
/// integration's own catalogs are fetched.
pub async fn row(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<RowQuery>,
) -> laravel::Result<Json<CatalogPage>> {
    Ok(Json(row_of(&integration(&user, id).await?, &query).await?))
}

/// The row's page from the integration.
pub(in crate::http::handlers::ui) async fn row_of(
    integration: &Integration,
    query: &RowQuery,
) -> laravel::Result<CatalogPage> {
    let known = enabled_catalogs(integration, None)
        .iter()
        .any(|catalog| catalog.id == query.id && catalog.kind == query.r#type);
    laravel::abort_if(!known, 404)?;
    let skip = query.skip.max(0);
    let mut key = format!("aiostreams_row_{}_{}_{}", integration.id, query.id, query.r#type);
    if skip > 0 {
        key.push_str(&format!("_skip{skip}"));
    }
    if let Some(Value::Array(items)) = php_cache::get(&key).await {
        return Ok(CatalogPage { items: Some(items) });
    }
    let Some(base) = integration.manifest_base_url() else {
        return Ok(CatalogPage { items: None });
    };
    let mut path = format!("catalog/{}/{}", query.r#type, query.id);
    if skip > 0 {
        path.push_str(&format!("/skip={skip}"));
    }
    let Ok(answer) = get(&format!("{base}/{path}.json"), 15).await else {
        return Ok(CatalogPage { items: None });
    };
    let items = if answer.successful() {
        metas(&answer.json)
    } else {
        Vec::new()
    };
    php_cache::put(&key, &Value::Array(items.clone()), ROW_SECONDS).await;
    Ok(CatalogPage { items: Some(items) })
}

/// A catalog answer's titles: those with an id.
fn metas(data: &Value) -> Vec<Value> {
    let metas = match data.get("metas") {
        Some(Value::Array(metas)) => metas.clone(),
        Some(Value::Object(metas)) => metas.values().cloned().collect(),
        _ => Vec::new(),
    };
    metas
        .into_iter()
        .filter(|item| item.is_object() && item.get("id").is_some_and(|id| !php::to_string(id).trim().is_empty()))
        .collect()
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct SearchQuery {
    #[serde(default)]
    term: String,
    #[serde(default)]
    r#type: Option<String>,
}

/// `search()`: the term in each searchable catalog (of the type picked), one result per id.
pub async fn search(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<SearchQuery>,
) -> laravel::Result<Json<Vec<Value>>> {
    Ok(Json(search_in(&integration(&user, id).await?, &query).await?))
}

/// The search over the integration's catalogs.
pub(in crate::http::handlers::ui) async fn search_in(
    integration: &Integration,
    query: &SearchQuery,
) -> laravel::Result<Vec<Value>> {
    let term = query.term.trim();
    if term.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let settings = GeneralSettings::load().await?;
    let service = AioStreams::new(integration, &settings, app_time::instant());
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for catalog in enabled_catalogs(integration, query.r#type.as_deref()) {
        if !catalog.searchable {
            continue;
        }
        let Some(data) = service
            .fetch_catalog(&catalog.kind, &catalog.id, 0, &[("search", term)])
            .await
        else {
            continue;
        };
        for item in metas(&data) {
            if seen.insert(php::to_string(&item["id"])) {
                results.push(item);
            }
        }
    }
    Ok(results)
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct TitleQuery {
    r#type: String,
    id: String,
    #[serde(default)]
    season: Option<i64>,
}

fn videos_key(integration: &Integration, id: &str) -> String {
    format!("aiostreams:videos:{}:{id}", integration.id)
}

fn meta_key(integration: &Integration, kind: &str, id: &str) -> String {
    format!("aiostreams:browse-meta:{}:{kind}:{id}", integration.id)
}

/// `fetchMeta()`'s meta, its episode list (kept under `episodeCacheKey()`) and the rest kept
/// for adding the title.
async fn fetch_meta(integration: &Integration, kind: &str, id: &str) -> laravel::Result<Option<Map<String, Value>>> {
    let settings = GeneralSettings::load().await?;
    let service = AioStreams::new(integration, &settings, app_time::instant());
    let Ok(Some(data)) = service.fetch_meta(kind, id).await else {
        return Ok(None);
    };
    let Some(Value::Object(mut meta)) = data.get("meta").cloned() else {
        return Ok(None);
    };
    if let Some(videos) = meta.remove("videos")
        && kind == "series"
        && php::truthy(&videos)
    {
        php_cache::put(&videos_key(integration, id), &videos, DETAIL_SECONDS).await;
    }
    php_cache::put(
        &meta_key(integration, kind, id),
        &Value::Object(meta.clone()),
        DETAIL_SECONDS,
    )
    .await;
    Ok(Some(meta))
}

/// The title's meta from when its details were opened, else fetched again.
async fn cached_meta(integration: &Integration, kind: &str, id: &str) -> laravel::Result<Option<Map<String, Value>>> {
    if let Some(Value::Object(meta)) = php_cache::get(&meta_key(integration, kind, id)).await {
        return Ok(Some(meta));
    }
    fetch_meta(integration, kind, id).await
}

/// The series' episode list, fetched again when it has expired (`loadSeasonEpisodes()`).
async fn videos(integration: &Integration, id: &str) -> laravel::Result<Vec<Value>> {
    let cached = php_cache::get(&videos_key(integration, id)).await;
    let videos = match cached {
        Some(videos) => videos,
        None => {
            let settings = GeneralSettings::load().await?;
            let service = AioStreams::new(integration, &settings, app_time::instant());
            let videos = match service.fetch_meta("series", id).await {
                Ok(Some(data)) => data.pointer("/meta/videos").cloned().unwrap_or_else(|| json!([])),
                _ => json!([]),
            };
            php_cache::put(&videos_key(integration, id), &videos, DETAIL_SECONDS).await;
            videos
        }
    };
    Ok(match videos {
        Value::Array(videos) => videos,
        Value::Object(videos) => videos.into_values().collect(),
        _ => Vec::new(),
    })
}

fn video_number(video: &Map<String, Value>, key: &str) -> i64 {
    video.get(key).map_or(0, php::int)
}

/// `$video[$a] ?? $video[$b]`.
fn coalesce(video: &Map<String, Value>, first: &str, second: &str) -> Option<String> {
    video
        .get(first)
        .filter(|value| !value.is_null())
        .or_else(|| video.get(second))
        .filter(|value| !value.is_null())
        .map(php::to_string)
}

/// A season's episodes, normalized (`normalizeEpisodeVideo()`).
fn season_episodes(library: &Library, videos: &[Value], season: i64) -> Vec<BrowseEpisode> {
    videos
        .iter()
        .filter_map(Value::as_object)
        .filter(|video| video_number(video, "season") == season)
        .map(|video| BrowseEpisode {
            episode: video_number(video, "episode"),
            title: coalesce(video, "title", "name"),
            overview: coalesce(video, "overview", "description"),
            thumbnail: coalesce(video, "thumbnail", "poster"),
            released: library
                .air_date(Some(video))
                .map(|at| at.strftime("%b %-d, %Y").to_string()),
            aired: library.has_aired(video),
        })
        .collect()
}

/// A title's details, or one season's episodes when `season` is asked for.
pub async fn detail(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TitleQuery>,
) -> laravel::Result<Json<TitleDetail>> {
    Ok(Json(detail_of(integration(&user, id).await?, &query).await?))
}

/// The title's details from the integration.
pub(in crate::http::handlers::ui) async fn detail_of(
    integration: Integration,
    query: &TitleQuery,
) -> laravel::Result<TitleDetail> {
    let settings = GeneralSettings::load().await?;
    let is_series = query.r#type == "series";
    let meta = match query.season {
        // `selectSeason()`: the details are already open
        Some(_) => None,
        None => match fetch_meta(&integration, &query.r#type, &query.id).await? {
            Some(meta) => Some(meta),
            None => {
                return Ok(TitleDetail {
                    meta: None,
                    seasons: Vec::new(),
                    season: None,
                    episodes: Vec::new(),
                });
            }
        },
    };
    let library = Library::new(integration, settings);
    let mut seasons = Vec::new();
    let mut season = None;
    let mut episodes = Vec::new();
    if is_series {
        let videos = videos(&library.integration, &query.id).await?;
        let mut numbers: Vec<i64> = videos
            .iter()
            .filter_map(Value::as_object)
            .map(|video| video_number(video, "season"))
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        season = query.season.or_else(|| numbers.first().copied());
        if let Some(season) = season {
            episodes = season_episodes(&library, &videos, season);
        }
        seasons = numbers;
    }
    Ok(TitleDetail {
        meta: meta.map(Value::Object),
        seasons,
        season,
        episodes,
    })
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct StreamsQuery {
    r#type: String,
    id: String,
    #[serde(default)]
    season: Option<i64>,
    #[serde(default)]
    episode: Option<i64>,
}

/// `playStream()`: the title's (or a series episode's) releases, each proxied before it reaches
/// the browser, to play in the in-app player.
pub async fn streams(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<StreamsQuery>,
) -> laravel::Result<Json<TitleStreams>> {
    let integration = integration(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    let kind = if query.r#type == "series" { "series" } else { "movie" };
    let none = |message: &str| TitleStreams {
        streams: Vec::new(),
        message: Some(lang::get(message)),
    };
    let meta = cached_meta(&integration, kind, &query.id).await?.unwrap_or_default();
    let library = Library::new(integration, settings.clone());

    // A series plays an episode, which must have aired to have streams
    let mut lookup = query.id.clone();
    let mut video: Option<Map<String, Value>> = None;
    let episode = match (kind, query.season, query.episode) {
        ("series", Some(season), Some(episode)) => Some((season, episode)),
        ("series", ..) => return Ok(Json(none("No playable streams found"))),
        _ => None,
    };
    if let Some((season, episode)) = episode {
        lookup = format!("{}:{season}:{episode}", query.id);
        video = videos(&library.integration, &query.id)
            .await?
            .into_iter()
            .filter_map(|video| match video {
                Value::Object(video) => Some(video),
                _ => None,
            })
            .find(|video| video_number(video, "season") == season && video_number(video, "episode") == episode);
        if video.as_ref().is_some_and(|video| !library.has_aired(video)) {
            return Ok(Json(none("This episode has not aired yet")));
        }
    }

    let service = AioStreams::new(&library.integration, &settings, app_time::instant());
    let Some(data) = service.fetch_streams(kind, &lookup).await else {
        return Ok(Json(none("Failed to load streams")));
    };
    let found: Vec<Map<String, Value>> = match data.get("streams") {
        Some(Value::Array(streams)) => streams
            .iter()
            .filter_map(|stream| stream.as_object().cloned())
            .collect(),
        Some(Value::Object(streams)) => streams
            .values()
            .filter_map(|stream| stream.as_object().cloned())
            .collect(),
        _ => Vec::new(),
    };

    let watch = watch_details(&library.integration, &query.id, &meta, episode, video.as_ref());
    let mut display_title = watch.title.clone().unwrap_or_else(|| lang::get("Unknown"));
    let mut player_id = format!("aiostreams-{}", query.id);
    if let Some((season, episode)) = episode {
        display_title.push_str(&format!(" - S{season:02}E{episode:02}"));
        if let Some(title) = &watch.episode_title {
            display_title.push_str(&format!(" - {title}"));
        }
        player_id.push_str(&format!("-{season}x{episode}"));
    }

    let mut streams = Vec::new();
    for (index, stream) in found.iter().enumerate() {
        // A release without a URL (a torrent hash, an external link) can't play here
        let Some(raw) = text(stream, "url") else {
            continue;
        };
        let extension = path_extension(&raw).to_lowercase();
        let format = if extension.is_empty() {
            "mp4".to_owned()
        } else {
            extension
        };
        let url = live_playback_url("", library.integration.id, &raw).await;
        let name = text(stream, "name");
        let details = text(stream, "title").or_else(|| text(stream, "description"));
        streams.push(BrowseStream {
            name: name
                .clone()
                .or_else(|| details.clone())
                .unwrap_or_else(|| lang::trans("Source :n", &[("n", &(index + 1))])),
            details: name.and(details),
            item: PlayerItem {
                id: player_id.clone(),
                stream_id: None,
                content_type: "aiostreams".to_owned(),
                playlist_id: None,
                series_id: None,
                season_number: episode.map(|(season, _)| season),
                title: watch.title.clone().unwrap_or_else(|| lang::get("Unknown")),
                display_title: display_title.clone(),
                logo: watch.thumbnail_url.clone(),
                url,
                format,
                kind: "aiostreams".to_owned(),
                edl_url: None,
                aiostreams: Some(watch.clone()),
            },
        });
    }
    Ok(Json(TitleStreams {
        message: streams.is_empty().then(|| lang::get("No playable streams found")),
        streams,
    }))
}

/// A filled text value of a Stremio object.
fn text(value: &Map<String, Value>, key: &str) -> Option<String> {
    value.get(key).filter(|value| php::truthy(value)).map(php::to_string)
}

/// `buildWatchContext()`: what the title's progress is saved with.
fn watch_details(
    integration: &Integration,
    id: &str,
    meta: &Map<String, Value>,
    episode: Option<(i64, i64)>,
    video: Option<&Map<String, Value>>,
) -> AioWatch {
    let from_video =
        |first: &str, second: &str| video.and_then(|video| text(video, first).or_else(|| text(video, second)));
    AioWatch {
        aio_item_id: id.to_owned(),
        aio_integration_id: integration.id,
        title: text(meta, "name"),
        episode_title: from_video("title", "name"),
        season_number: episode.map(|(season, _)| season),
        episode_number: episode.map(|(_, number)| number),
        thumbnail_url: from_video("thumbnail", "poster").or_else(|| text(meta, "poster")),
        backdrop_url: text(meta, "background"),
        rating: text(meta, "imdbRating"),
        year: text(meta, "releaseInfo").or_else(|| text(meta, "year")),
        plot: from_video("overview", "description").or_else(|| text(meta, "description")),
    }
}

#[laravel::input]
#[validate(anyone)]
pub struct AddInput {
    r#type: String,
    id: String,
    #[serde(default)]
    profile_id: Option<String>,
}

/// `profileIdFromData()`.
fn profile_id(picked: Option<&str>) -> Option<i64> {
    picked.and_then(|id| id.trim().parse().ok())
}

fn meta_name(meta: &Map<String, Value>) -> String {
    meta.get("name")
        .filter(|name| !name.is_null())
        .map(php::to_string)
        .unwrap_or_else(|| "Unknown".to_owned())
}

/// "Add to Library" for the title open: a movie with its stream resolve queued
/// (`addMovieToLibrary()`), or a series without its episodes (`addSeriesToLibrary()`).
pub async fn add(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AddInput>,
) -> laravel::Result<Redirect> {
    let integration = integration(&user, id).await?;
    // Only movies and series can be stored; other addon types can only be browsed
    if !matches!(input.r#type.as_str(), "movie" | "series") {
        return Ok(Redirect::back());
    }
    let Some(meta) = cached_meta(&integration, &input.r#type, &input.id).await? else {
        toast("error", "Failed to load details", None)?;
        return Ok(Redirect::back());
    };
    let owner = integration.user_id.unwrap_or(user.id);
    let library = Library::new(integration, GeneralSettings::load().await?);
    let profile = profile_id(input.profile_id.as_deref());
    if input.r#type == "movie" {
        let Some(channel_id) = library.add_movie(&input.id, &meta, profile).await? else {
            toast("warning", "Already added to library", None)?;
            return Ok(Redirect::back());
        };
        notify(vec![channel_id], Vec::new(), owner, meta_name(&meta)).await?;
        toast("success", "Added - resolving stream, check back shortly", None)?;
    } else {
        let found = library.find_or_create_series(&input.id, &meta, profile).await?;
        if !found.created {
            toast("warning", "Already added to library", None)?;
            return Ok(Redirect::back());
        }
        library.queue_tmdb_enrichment(None, Some(found.series.id)).await?;
        toast(
            "success",
            "Series added - add individual episodes to resolve their streams",
            None,
        )?;
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct EpisodesInput {
    id: String,
    /// `{season}:{episode}` keys.
    #[serde(default)]
    episodes: Vec<String>,
}

/// `addSelectedEpisodesToLibrary()`: the picked episodes (from any season) added to the
/// series, which is added first when it's missing.
pub async fn add_episodes(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<EpisodesInput>,
) -> laravel::Result<Redirect> {
    let integration = integration(&user, id).await?;
    if input.episodes.is_empty() {
        return Ok(Redirect::back());
    }
    let Some(meta) = cached_meta(&integration, "series", &input.id).await? else {
        toast("error", "Failed to load details", None)?;
        return Ok(Redirect::back());
    };
    let owner = integration.user_id.unwrap_or(user.id);
    let library = Library::new(integration, GeneralSettings::load().await?);
    let videos = videos(&library.integration, &input.id).await?;
    let series = library.find_or_create_series(&input.id, &meta, None).await?.series;

    let mut added = 0;
    let mut skipped = 0;
    let mut dispatched = Vec::new();
    let mut seen = HashSet::new();
    for key in &input.episodes {
        let Some((season, episode)) = key.split_once(':') else {
            continue;
        };
        let (season, episode) = (php::int(&json!(season)), php::int(&json!(episode)));
        if !seen.insert((season, episode)) {
            continue;
        }
        let video = videos
            .iter()
            .filter_map(Value::as_object)
            .find(|video| video_number(video, "season") == season && video_number(video, "episode") == episode);
        match library.create_episode(&series, season, episode, video).await? {
            Some(row) => {
                added += 1;
                if row.enabled {
                    dispatched.push(row.id);
                }
            }
            None => skipped += 1,
        }
    }

    if added > 0 {
        library.queue_tmdb_enrichment(None, Some(series.id)).await?;
    }
    if !dispatched.is_empty() {
        notify(Vec::new(), dispatched, owner, series.name.clone().unwrap_or_default()).await?;
    }
    if added == 0 {
        toast("warning", "Selected episodes are already in the library", None)?;
        return Ok(Redirect::back());
    }
    let mut message = lang::choice(
        ":count episode added - resolving streams, check back shortly|:count episodes added - resolving streams, check back shortly",
        added,
        &[("count", &added)],
    );
    if skipped > 0 {
        message.push(' ');
        message.push_str(&lang::trans("(:count already in library)", &[("count", &skipped)]));
    }
    toast("success", &message, None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct BulkInput {
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    include_latest_season: bool,
}

/// `bulkItemsFromArguments()`: the selection's valid `{type, id}` pairs, once each, capped.
fn bulk_items(items: &[Value]) -> Vec<Value> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter_map(|item| {
            let kind = item.get("type")?.as_str()?;
            let id = item.get("id")?.as_str()?;
            (matches!(kind, "movie" | "series") && !id.trim().is_empty()).then_some((kind, id))
        })
        .filter(|(kind, id)| seen.insert(format!("{kind}:{id}")))
        .take(AIOSTREAMS_ADD_MAX_ITEMS)
        .map(|(kind, id)| json!({"type": kind, "id": id}))
        .collect()
}

/// `bulkAddToLibraryAction()`: the titles checked on the cards, added by a queued job.
pub async fn bulk_add(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<BulkInput>,
) -> laravel::Result<Redirect> {
    let integration = integration(&user, id).await?;
    let items = bulk_items(&input.items);
    if items.is_empty() {
        return Ok(Redirect::back());
    }
    let series_count = items.iter().filter(|item| item["type"] == "series").count();
    if input.include_latest_season && series_count > AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON {
        let body = lang::trans(
            ":count series selected, the limit with \"Include latest season\" is :max. Turn it off or select fewer series.",
            &[
                ("count", &series_count),
                ("max", &AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON),
            ],
        );
        toast("error", "Too many series to include their latest season", Some(&body))?;
        invalid!("include_latest_season" => body);
    }
    let count = items.len() as i64;
    AddAioStreamsItemsToLibrary {
        integration_id: integration.id,
        items,
        profile_id: profile_id(input.profile_id.as_deref()),
        include_latest_season: input.include_latest_season,
    }
    .dispatch()
    .await?;
    let message = lang::choice(
        "Adding :count title to the library|Adding :count titles to the library",
        count,
        &[("count", &count)],
    );
    toast("success", &message, Some("You'll get a notification when it's done."))?;
    Ok(Redirect::back())
}

pub(in crate::http::handlers::ui::media) fn routes(route: &mut Router) {
    route.get(&format!("{PATH}/{{record}}/browse"), show);
    route.get(&format!("{PATH}/{{record}}/browse/catalog"), row);
    route.get(&format!("{PATH}/{{record}}/browse/search"), search);
    route.get(&format!("{PATH}/{{record}}/browse/detail"), detail);
    route.get(&format!("{PATH}/{{record}}/browse/streams"), streams);
    route.post(&format!("{PATH}/{{record}}/browse/add"), add);
    route.post(&format!("{PATH}/{{record}}/browse/episodes"), add_episodes);
    route.post(&format!("{PATH}/{{record}}/browse/bulk"), bulk_add);
}
