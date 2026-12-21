//! The Series list's row actions (`SeriesResource::getTableActions()`) and bulk actions
//! (`getBulkActionSchema()`): move, the poster, the metadata, TMDB and .strm actions, Find &
//! Replace, the episodes' probing, enable, disable and delete.

use crate::media::tmdb::manual::Kind;
use crate::media::tmdb::selection;
use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values};
use laravel::prelude::*;
use laravel_http::validation::ValidAll;

use super::{PATH, find, owned};
use crate::http::handlers::ui::content::add_to::{self, CustomPlaylistForm, Item};
use crate::http::handlers::ui::content::categories::actions::{TargetSearch, move_targets_for};
use crate::http::handlers::ui::content::channels::actions::probe_items;
use crate::http::handlers::ui::content::find_replace::{self, FindReplaceForm, Pattern};
use crate::http::handlers::ui::content::tmdb;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, Selection, fresh_timestamp};
use crate::http::handlers::ui::resource::{Action, Choice, Field, Icon, Variant, toast};
use crate::jobs::{ProcessSeriesMetadata, QueueCachedContentDownloads, RunFollowUps};
use crate::media::logo_cache;
use crate::models::{Category, Episode, Series, User};
use crate::playlist::find_replace::{Options, Scope};
use crate::playlist::follow_ups::{FollowUp, StrmScope, TmdbLookup};
use crate::support::lang;

const PROBE: &str = "Probe all episodes of this series with ffprobe to collect stream metadata (codec, resolution, bitrate, HDR). This data enables Trash Guide naming with stream-stat-based detection.";

/// The row's menu (`getTableActions()`'s `ActionGroup`).
pub(super) fn row_actions() -> Vec<Action> {
    let one = format!("{PATH}/{{key}}");
    vec![
        Action::group(
            "actions",
            "Actions",
            vec![
                Action::post("move", "Move Series to Category", format!("{one}/move"))
                    .icon(Icon::ArrowLeftRight)
                    .confirm(
                        "Move Series to Category",
                        Some("Move the series to another category."),
                        "Move now",
                    )
                    .field(
                        Field::search_select(
                            "category",
                            "Category",
                            format!("{one}/move-targets"),
                            &[],
                            BTreeMap::new(),
                        )
                        .single()
                        .help("Select the category you would like to move the series to."),
                    )
                    .rules_from::<MoveForm>(),
                Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", format!("{one}/fetch-tmdb"))
                    .icon(Icon::Film)
                    .confirm(
                        "Fetch TMDB Metadata",
                        Some("Fetch full metadata (plot, artwork, cast, genres, episodes) plus TMDB, TVDB and IMDB IDs for this title from The Movie Database."),
                        "Fetch metadata now",
                    )
                    .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                        "Overwrite existing TMDB metadata? If disabled, only series missing metadata are fetched.",
                    )),
                super::super::tmdb::manual_search_action(format!("{one}/manual-tmdb"), Kind::Tv),
                Action::post("process", "Fetch Provider Metadata", format!("{one}/process"))
                    .icon(Icon::Download)
                    .confirm(
                        "Fetch Provider Metadata",
                        Some("Process series now? This will fetch all episodes and seasons for this series."),
                        "Yes, process now",
                    )
                    .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                        "Overwrite existing metadata? If disabled, it will only fetch and process episodes for the Series.",
                    )),
                Action::post("sync", "Sync Series .strm files", format!("{one}/sync-strm"))
                    .icon(Icon::FileDown)
                    .confirm(
                        "Sync Series .strm files",
                        Some("Sync series .strm files now? This will generate .strm files for this series at the path set for this series."),
                        "Yes, sync now",
                    ),
                Action::post("probe", "Probe Episode Streams", format!("{one}/probe"))
                    .icon(Icon::Signal)
                    .confirm("Probe Episode Streams", Some(PROBE), "Start probing"),
                cache_seasons_action("{key}", "", Vec::new()),
                cache_all_action(""),
                Action::delete("delete", "Delete", one.clone()).confirm(
                    "Delete",
                    Some("Are you sure you want to delete this series? This will delete all episodes and seasons for this series. This action cannot be undone."),
                    "Yes, delete series",
                ),
            ],
        ),
        Action::visit("edit", "Edit", format!("{one}/edit"))
            .icon(Icon::Pencil)
            .icon_only()
            .slide_over(),
        Action::visit("view", "View", one).icon(Icon::Eye).icon_only(),
    ]
}

/// "Cache seasons" on one series (`getCacheSeasonsAction()`): its seasons, each with its
/// episode count, to pick from, its confirmation naming `name`.
pub(in crate::http::handlers::ui::content) fn cache_seasons_action(
    key: &str,
    name: &str,
    seasons: Vec<(String, String, Option<String>)>,
) -> Action {
    Action::post("cache_seasons", "Cache seasons", format!("{PATH}/{key}/cache-seasons"))
        .icon(Icon::Download)
        .confirm(
            "Cache seasons",
            Some(&lang::trans(
                "Queue background downloads of every episode in the selected seasons of \":name\" to local storage, or request them from Sonarr if Sonarr is set up for caching. Episodes that are already cached or queued are skipped.",
                &[("name", &name)],
            )),
            "Cache seasons",
        )
        .field(Field::checkboxes("seasons", "Seasons", seasons))
        .rules_from::<SeasonsForm>()
}

/// Cache seasons for a series' page header (`EditSeries` and `ViewSeries`): while caching is
/// on and the series is on a playlist with episodes to cache.
pub(in crate::http::handlers::ui::content) async fn cache_seasons_header(
    series: &Series,
) -> laravel::Result<Option<Action>> {
    if series.playlist_id.is_none()
        || !crate::proxy::cached::is_enabled(&crate::support::settings::GeneralSettings::load().await?)
    {
        return Ok(None);
    }
    let seasons = season_choices(&[series.id])
        .await?
        .remove(&series.id)
        .unwrap_or_default();
    if seasons.is_empty() {
        return Ok(None);
    }
    let name = series.name.clone().unwrap_or_default();
    Ok(Some(cache_seasons_action(&series.id.to_string(), &name, seasons)))
}

/// "Cache all episodes" on one series (`getCacheAllEpisodesAction()`), its confirmation naming
/// `name`.
pub(in crate::http::handlers::ui::content) fn cache_all_action(name: &str) -> Action {
    Action::post("cache_all_episodes", "Cache all episodes", format!("{PATH}/{{key}}/cache-all"))
        .icon(Icon::Download)
        .confirm(
            "Cache all episodes?",
            Some(&lang::trans(
                "Queue background downloads of every episode of \":name\" to local storage, or add the series to Sonarr if Sonarr is set up for caching. Episodes that are already cached or queued are skipped.",
                &[("name", &name)],
            )),
            "Cache all episodes",
        )
}

/// Each series' seasons with their episode counts, as Cache seasons offers them.
pub(in crate::http::handlers::ui::content) async fn season_choices(
    series_ids: &[i64],
) -> laravel::Result<BTreeMap<i64, Vec<(String, String, Option<String>)>>> {
    let mut choices: BTreeMap<i64, Vec<(String, String, Option<String>)>> = BTreeMap::new();
    if series_ids.is_empty() {
        return Ok(choices);
    }
    let rows: Vec<(i64, i32, i64)> = db::table("episodes")
        .select([
            db::col("series_id").into(),
            db::col("season").into(),
            db::raw!("COUNT(*)").alias("episode_count"),
        ] as [db::Selection; 3])
        .filter(
            db::col("series_id").is_in(series_ids.to_vec())
                & db::col("season").is_not_null()
                & db::col("is_aio_failover_clone").eq(false),
        )
        .group_by(["series_id", "season"])
        .order_by(db::col("series_id").asc())
        .order_by(db::col("season").asc())
        .get()
        .await?;
    for (series_id, season, count) in rows {
        let label = lang::choice(
            "Season :season (:count episode)|Season :season (:count episodes)",
            count,
            &[("season", &season), ("count", &count)],
        );
        choices
            .entry(series_id)
            .or_default()
            .push((season.to_string(), label, None));
    }
    Ok(choices)
}

/// "Cache all episodes" (`QueueCacheDownloads`, `series`).
pub async fn cache_all(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    queue_cache(&user, vec![series.id], None).await
}

#[laravel::input]
#[validate(anyone)]
pub struct SeasonsForm {
    #[validate(required, min_items(1), label = "Seasons")]
    seasons: Vec<String>,
}

/// "Cache seasons": only the picked seasons' episodes.
pub async fn cache_seasons(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<SeasonsForm>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    let seasons = input
        .seasons
        .iter()
        .map(|season| crate::support::numbers::int(season))
        .collect();
    queue_cache(&user, vec![series.id], Some(seasons)).await
}

/// "Cache all episodes" on the selection.
pub async fn cache_all_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    queue_cache(&user, ids, None).await
}

/// The series' episodes queued in the background, which sends one summary.
async fn queue_cache(user: &User, ids: Vec<i64>, seasons: Option<Vec<i64>>) -> laravel::Result<Redirect> {
    QueueCachedContentDownloads {
        kind: "series".to_owned(),
        ids,
        user_id: user.id,
        seasons,
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Caching started",
        Some(&lang::get(
            "Cache downloads are being queued in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// The bulk actions, a menu per section (`BulkModalActionGroup::section()`).
pub(super) async fn bulk_actions(user: &User) -> laravel::Result<Vec<Action>> {
    let caching = crate::proxy::cached::is_enabled(&crate::support::settings::GeneralSettings::load().await?);
    let url = |path: &str| format!("{PATH}/{path}");
    let playlist_and_groups = vec![
        add_to::custom_playlist_action(
            user,
            url("custom-playlist"),
            &url("custom-playlist-categories"),
            Item::Series,
            true,
        )
        .await?,
        Action::post("move", "Move Series to Category", url("move"))
            .icon(Icon::ArrowLeftRight)
            .confirm(
                "Move Series to Category",
                Some("Move the category series to another category."),
                "Move now",
            )
            .field(
                Field::search_select("category", "Category", url("move-targets"), &[], BTreeMap::new())
                    .single()
                    .help("Select the category you would like to move the series to."),
            )
            .rules_from::<MoveForm>(),
    ];
    let poster = vec![
        Action::post("set_poster_url", "Set poster URL", url("poster"))
            .icon(Icon::Link)
            .confirm(
                "Set poster URL",
                Some("Apply a single poster URL to all selected series. Leave empty to remove custom posters."),
                "Apply URL",
            )
            .field(
                Field::text("cover", "Series poster URL")
                    .asset_picker()
                    .help("Leave empty to remove custom poster URL and use placeholder fallback."),
            ),
        Action::post(
            "refresh_logo_cache",
            "Refresh poster cache (selected)",
            url("refresh-poster-cache"),
        )
        .icon(Icon::RefreshCw)
        .confirm(
            "Refresh poster cache (selected)",
            Some("Clear cached poster images for selected series so they are fetched again on the next request."),
            "Refresh selected cache",
        ),
    ];
    let metadata = vec![
        Action::post("process", "Fetch Provider Metadata", url("process"))
            .icon(Icon::Download)
            .confirm(
                "Fetch Provider Metadata",
                Some("Process selected series now? This will fetch all episodes and seasons for this series. This may take a while depending on the number of series selected."),
                "Yes, process now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing metadata? Episodes and seasons will always be fetched/updated.",
            )),
        Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", url("fetch-tmdb-selected"))
            .icon(Icon::Search)
            .confirm(
                "Fetch TMDB Metadata",
                Some("Search TMDB for matching TV series and fetch full metadata (plot, artwork, cast, genres, seasons and episodes) plus TMDB, TVDB and IMDB IDs for the selected series? This also enables Trash Guides compatibility for Sonarr."),
                "Yes, fetch metadata now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing TMDB metadata? If disabled, only series missing metadata are fetched.",
            )),
        Action::post("sync", "Sync Series .strm files", url("sync-strm-selected"))
            .icon(Icon::FileDown)
            .confirm(
                "Sync Series .strm files",
                Some("Sync selected series .strm files now? This will generate .strm files for the selected series at the path set for the series."),
                "Yes, sync now",
            ),
    ];
    let find_replace = vec![
        find_replace::bulk_action(
            user,
            "series",
            &url("find-replace-selected"),
            "Select what you would like to find and replace in the selected epg channels.",
            &[("name", "Series Name"), ("genre", "Genre"), ("plot", "Plot")],
        )
        .await?,
    ];
    let probing = vec![
        Action::post("enable-probing", "Enable Probing", url("enable-probing"))
            .icon(Icon::Signal)
            .confirm(
                "Enable Probing",
                Some("Enable stream probing for all episodes of the selected series. They will be included in stream probing jobs."),
                "Enable now",
            ),
        Action::post("disable-probing", "Disable Probing", url("disable-probing"))
            .icon(Icon::Signal)
            .variant(Variant::Outline)
            .confirm(
                "Disable Probing",
                Some("Disable stream probing for all episodes of the selected series. They will be excluded from stream probing jobs."),
                "Disable now",
            ),
        Action::post("probe-streams", "Probe Streams", url("probe"))
            .icon(Icon::Signal)
            .confirm(
                "Probe Streams",
                Some("Probe the episodes of the selected series with ffprobe to collect stream metadata (codec, resolution, bitrate, HDR). This data enables Trash Guide naming with stream-stat-based detection."),
                "Start probing",
            ),
    ];
    let enabling = vec![
        Action::post("enable", "Enable selected", url("enable"))
            .icon(Icon::CircleCheck)
            .confirm(
                "Enable selected",
                Some("Enable the selected channel(s) now?"),
                "Yes, enable now",
            ),
        Action::post("disable", "Disable selected", url("disable"))
            .icon(Icon::CircleX)
            .variant(Variant::Destructive)
            .confirm(
                "Disable selected",
                Some("Disable the selected channel(s) now?"),
                "Yes, disable now",
            ),
        Action::delete("delete", "Delete selected", PATH).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        ),
    ];
    Ok([
        Action::group("playlist_groups", "Playlist & Groups", playlist_and_groups),
        Action::group("poster", "Poster", poster),
        Action::group("metadata", "Series Metadata", metadata),
        Action::group("find_replace", "Find & Replace", find_replace),
        Action::group("probing", "Probing", probing),
    ]
    .into_iter()
    .chain(caching.then(|| {
        Action::group(
            "caching",
            "Caching",
            vec![
                Action::post("cache_all_episodes", "Cache all episodes", url("cache-all"))
                    .icon(Icon::Download)
                    .confirm(
                        "Cache all episodes from selected series?",
                        Some("Queue background downloads of every episode of every selected series to local storage, or add each series to Sonarr if Sonarr is set up for caching. Episodes that are already cached, queued, or have no cacheable source URL are skipped."),
                        "Cache all episodes",
                    ),
            ],
        )
    }))
    .chain([Action::group("enable_disable", "Enable / Disable", enabling)])
    .collect())
}

/// The selected series that are the user's, in id order.
async fn ids(user: &User, keys: &[String], selection: Option<&Selection>) -> laravel::Result<Vec<i64>> {
    // Select all: every row of the table's query (`selection::series_ids`)
    if let Some(selection) = selection {
        return super::super::selection::series_ids(user, selection).await;
    }
    let keys: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user)
        .filter(Series::id.is_in(keys))
        .order_by(Series::id.asc())
        .pluck(Series::id)
        .await
}

/// The selected series, or the row's.
async fn targets(
    user: &User,
    id: Option<i64>,
    keys: &[String],
    selection: Option<&Selection>,
) -> laravel::Result<Vec<i64>> {
    match id {
        Some(id) => Ok(vec![find(user, id).await?.id]),
        None => ids(user, keys, selection).await,
    }
}

pub async fn custom_playlist(
    user: Authenticated<User>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    add_to::add_items_to_custom_playlist(&user, &input, ids, Item::Series).await
}

/// The categories the selection may move to: any of the user's, labeled "name (playlist)".
pub async fn move_targets(
    user: Authenticated<User>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(move_targets_for(&user, None, query.search.as_deref()).await?))
}

/// The categories a series may move to: its own playlist's.
pub async fn series_move_targets(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TargetSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let series = find(&user, id).await?;
    Ok(Json(
        move_targets_for(&user, series.playlist_id.or(Some(0)), query.search.as_deref()).await?,
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct MoveForm {
    #[serde(default)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(required, min_items(1), label = "Category")]
    category: Vec<String>,
}

/// "Move Series to Category" (`MoveSeries`): the series of the category's playlist join it;
/// the others are skipped by name, each with a warning.
async fn move_series(user: &User, id: Option<i64>, input: &MoveForm) -> laravel::Result<Redirect> {
    let ids = targets(user, id, &input.keys, input.selection.as_ref()).await?;
    let target_id: i64 = input.category[0].parse().map_err(|_| laravel::abort(404))?;
    let category = Category::query()
        .filter(Category::user_id.eq(user.id))
        .filter(Category::id.eq(target_id))
        .first()
        .await?
        .or_abort(404)?;
    if category.is_merged {
        laravel::validation::invalid!(category => lang::get(
            "Series cannot be assigned to a merged category; assign them to one of its child categories instead.",
        ));
    }
    let (_, skipped) = crate::playlist::categories::move_series(&ids, &category, fresh_timestamp().await?).await?;
    for name in skipped {
        toast(
            "warning",
            "Warning",
            Some(&format!(
                r#"Cannot move "{}" to "{name}" as they belong to different playlists."#,
                category.name.clone().unwrap_or_default()
            )),
        )?;
    }
    let body = if id.is_some() {
        "The series has been moved to the chosen category."
    } else {
        "The category series have been moved to the chosen category."
    };
    toast("success", "Series moved to category", Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn move_one(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MoveForm>,
) -> laravel::Result<Redirect> {
    move_series(&user, Some(id), &input).await
}

pub async fn move_selected(user: Authenticated<User>, Valid(input): Valid<MoveForm>) -> laravel::Result<Redirect> {
    move_series(&user, None, &input).await
}

/// `UpdateSeries`: one column set on every selected series, 100 at a time.
async fn update(ids: &[i64], values: Values) -> laravel::Result<()> {
    let values = values.set("updated_at", fresh_timestamp().await?);
    for chunk in ids.chunks(crate::playlist::channels::UPDATE_BATCH) {
        Series::query()
            .filter(Series::id.is_in(chunk.iter().copied()))
            .update_values(values.clone())
            .await?;
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct PosterForm {
    #[validate(required)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[validate(url, label = "Series poster URL")]
    cover: Option<String>,
}

/// "Set poster URL" (`UpdateSeries` with `cover`): an empty one clears it.
pub async fn poster(user: Authenticated<User>, Valid(input): Valid<PosterForm>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let cover = input.cover.filter(|cover| !cover.is_empty());
    update(&ids, Values::new().set("cover", cover)).await?;
    toast(
        "success",
        "Poster URL updated",
        Some(&lang::get("The poster URL has been updated for the selected series.")),
    )?;
    Ok(Redirect::back())
}

/// "Refresh poster cache (selected)" (`RefreshSeriesPosters`).
pub async fn refresh_poster_cache(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let mut covers = Vec::new();
    for chunk in ids.chunks(500) {
        covers.extend(
            Series::query()
                .filter(Series::id.is_in(chunk.iter().copied()))
                .pluck(Series::cover)
                .await?
                .into_iter()
                .flatten()
                .filter(|cover| !cover.is_empty() && cover != "0"),
        );
    }
    let cleared = logo_cache::clear_by_urls(covers.iter().map(String::as_str));
    toast(
        "success",
        "Selected series cache refreshed",
        Some(&format!("Removed {cleared} cache file(s) for selected series posters.")),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct MetadataForm {
    #[serde(default)]
    keys: Vec<String>,
    selection: Option<Selection>,
    #[serde(default)]
    overwrite_existing: bool,
}

/// `ProcessSeries` over the series (the row's doesn't sync its stream files).
pub(super) async fn process_series(
    ids: Vec<i64>,
    overwrite_existing: bool,
    sync_stream_files: bool,
) -> laravel::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    ProcessSeriesMetadata {
        series_ids: Some(ids),
        playlist_id: None,
        all_playlists: false,
        user_id: None,
        notify: true,
        overwrite_existing,
        sync_stream_files: Some(sync_stream_files),
        import: false,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Manual TMDB Search"'s pick on one series (`ApplyTmdbMatch`): its TMDB, TVDB and IMDB IDs
/// and full metadata.
pub async fn manual_tmdb(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<super::super::tmdb::Picked>,
) -> laravel::Result<Redirect> {
    let series = super::find(&user, id).await?;
    let result = match super::super::tmdb::client().await? {
        Some(client) => selection::apply_series(&client, series, input.tmdb_id, fresh_timestamp().await?).await?,
        None => None,
    };
    super::super::tmdb::applied_toast(result, true)?;
    Ok(Redirect::back())
}

/// "Fetch Provider Metadata" on the row's series.
pub async fn process(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    process_series(vec![series.id], input.overwrite_existing, false).await?;
    toast(
        "success",
        "Series is being processed",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Fetch Provider Metadata" on the selection.
pub async fn process_selected(
    user: Authenticated<User>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    process_series(ids, input.overwrite_existing, true).await?;
    toast(
        "success",
        "Series are being processed",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// `FetchTmdbMetadata` with scope `items`.
async fn fetch_series_tmdb(user: &User, ids: &[i64], overwrite_existing: bool) -> laravel::Result<()> {
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope: crate::media::tmdb::scope::Scope {
                series_ids: Some(ids.iter().copied().map(Into::into).collect()),
                ..Default::default()
            },
            overwrite_existing,
            user_id: Some(user.id),
            ..TmdbLookup::default()
        })],
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Fetch TMDB Metadata" on the row's series.
pub async fn fetch_tmdb(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    if !tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let series = find(&user, id).await?;
    fetch_series_tmdb(&user, &[series.id], input.overwrite_existing).await?;
    toast(
        "success",
        "TMDB Search Started",
        Some(&lang::get(
            "Fetching metadata from TMDB. Check the logs or refresh the page in a few seconds.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch TMDB Metadata" on the selection.
pub async fn fetch_tmdb_selected(
    user: Authenticated<User>,
    Valid(input): Valid<MetadataForm>,
) -> laravel::Result<Redirect> {
    if !tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    if !ids.is_empty() {
        fetch_series_tmdb(&user, &ids, input.overwrite_existing).await?;
    }
    toast(
        "success",
        &format!("Fetching TMDB/TVDB IDs for {} series", ids.len()),
        Some(&lang::get(
            "The TMDB metadata fetch has been started. You will be notified when it is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// `SyncSeriesStrm` over the series.
async fn sync_series(ids: Vec<i64>) -> laravel::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    RunFollowUps {
        steps: vec![FollowUp::SeriesStrm(StrmScope {
            ids: Some(ids),
            ..StrmScope::default()
        })],
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Sync Series .strm files" on the row's series.
pub async fn sync_strm(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    sync_series(vec![series.id]).await?;
    toast(
        "success",
        "Series .strm files are being synced",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Sync Series .strm files" on the selection.
pub async fn sync_strm_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    sync_series(ids(&user, &input.keys, input.selection.as_ref()).await?).await?;
    toast(
        "success",
        ".strm files are being synced for selected series",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Find & Replace" on the selection (`FindReplaceSeries` with `ids`).
pub async fn find_replace_selected(
    user: Authenticated<User>,
    ValidAll((input, pattern), _): ValidAll<(FindReplaceForm, Pattern)>,
) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    let column = match input.column().as_deref() {
        Some(column @ ("name" | "genre" | "plot")) => column.to_owned(),
        _ => "name".to_owned(),
    };
    find_replace::queue(
        &user,
        "SeriesFindAndReplace",
        Options {
            target: "series".to_owned(),
            reset: false,
            column: Some(column),
            use_regex: pattern.use_regex,
            find_replace: pattern.find(),
            replace_with: pattern.replacement(),
            scope: Scope {
                ids: Some(ids),
                user_id: Some(user.id),
                ..Scope::default()
            },
        },
    )
    .await?;
    find_replace::started()?;
    Ok(Redirect::back())
}

/// `UpdateEpisodes` with `series_ids`: probing switched for every episode of the selection
/// (turning it on skips the AIOStreams-managed ones).
async fn episodes_probing(
    user: &User,
    keys: &[String],
    selection: Option<&Selection>,
    enabled: bool,
) -> laravel::Result<()> {
    let ids = ids(user, keys, selection).await?;
    for chunk in ids.chunks(100) {
        let mut episodes = Episode::query().filter(Episode::series_id.is_in(chunk.iter().copied()));
        if enabled {
            episodes = episodes.filter(Episode::aio_item_id.is_null());
        }
        episodes
            .update_values(
                db::Values::new()
                    .set("probe_enabled", enabled)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(())
}

pub async fn enable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    episodes_probing(&user, &input.keys, input.selection.as_ref(), true).await?;
    toast(
        "success",
        "Stream probing enabled",
        Some(&lang::get(
            "Stream probing has been enabled for all episodes of the selected series.",
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn disable_probing(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    episodes_probing(&user, &input.keys, input.selection.as_ref(), false).await?;
    toast(
        "success",
        "Stream probing disabled",
        Some(&lang::get(
            "Stream probing has been disabled for all episodes of the selected series.",
        )),
    )?;
    Ok(Redirect::back())
}

/// `ProbeSeries`: the series' episodes that may be probed (not AIOStreams-managed, probing
/// on), probed again, then the toast saying whether any were. PHP said probing started even
/// when every episode had probing off and nothing was queued.
async fn probe_series(user: &User, ids: &[i64]) -> laravel::Result<()> {
    let mut episode_ids = Vec::new();
    for chunk in ids.chunks(1000) {
        episode_ids.extend(
            Episode::query()
                .filter(Episode::series_id.is_in(chunk.iter().copied()))
                .filter(Episode::aio_item_id.is_null())
                .filter(Episode::probe_enabled.eq(true))
                .order_by(Episode::id.asc())
                .pluck(Episode::id)
                .await?,
        );
    }
    if episode_ids.is_empty() {
        return toast(
            "warning",
            "No episodes queued",
            Some(&lang::get(
                "None of the selected series have episodes with stream probing enabled.",
            )),
        );
    }
    probe_items(user, Vec::new(), episode_ids).await?;
    probing_started()
}

pub(super) fn probing_started() -> laravel::Result<()> {
    toast(
        "success",
        "Stream probing started",
        Some(&lang::get(
            "Stream probing is running in the background. You will be notified once the process is complete.",
        )),
    )
}

/// "Probe Episode Streams" on the row's series.
pub async fn probe(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    probe_series(&user, &[series.id]).await?;
    Ok(Redirect::back())
}

/// "Probe Streams" on the selection.
pub async fn probe_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    probe_series(&user, &ids).await?;
    Ok(Redirect::back())
}

pub async fn enable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    update(&ids, Values::new().set("enabled", true)).await?;
    toast(
        "success",
        "Selected series enabled",
        Some(&lang::get("The selected series have been enabled.")),
    )?;
    Ok(Redirect::back())
}

pub async fn disable(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    update(&ids, Values::new().set("enabled", false)).await?;
    toast(
        "success",
        "Selected series disabled",
        Some(&lang::get("The selected series have been disabled.")),
    )?;
    Ok(Redirect::back())
}

/// Deletes the series; their seasons, episodes, failovers and custom playlist links go with
/// them (the tables' cascades).
async fn delete(ids: &[i64]) -> laravel::Result<()> {
    for chunk in ids.chunks(100) {
        Series::query()
            .filter(Series::id.is_in(chunk.iter().copied()))
            .delete()
            .await?;
    }
    Ok(())
}

/// "Delete" on the row's series.
pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    delete(&[series.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

/// "Delete selected".
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let ids = ids(&user, &input.keys, input.selection.as_ref()).await?;
    delete(&ids).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
