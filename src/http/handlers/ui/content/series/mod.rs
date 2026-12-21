//! Series (`SeriesResource`): the user's series, one tab per playlist, with their sort order
//! and switch, the status, ID and probe filters, and the header's merge, metadata, TMDB,
//! .strm sync, date sort and Find & Replace actions, and Add Series.

pub(super) mod actions;
pub(super) mod add;
pub(super) mod episodes;
pub(super) mod form;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_http::validation::ValidAll;
use laravel_rust_wayfinder::Page;

use super::custom_playlist::CustomScope;
use super::find_replace::{self, Pattern};
use super::merge::{self, Content, MergeForm, UnmergePlaylistForm};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Tone, toast,
};
use crate::jobs::{ProcessSeriesMetadata, RunFollowUps};
use crate::media::logos::Logos;
use crate::models::{Playlist, Series, User};
use crate::playlist::find_replace::{Options, Scope};
use crate::playlist::follow_ups::{FollowUp, StrmScope, TmdbLookup};
use crate::playlist::groups::decimal;
use crate::playlist::output::m3u::Environment;
use crate::playlist::rules;
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

pub(super) const PATH: &str = "/series";

/// The columns sorted as they are.
const SORTABLE: &[&str] = &[
    "name",
    "sort",
    "enabled",
    "release_date",
    "rating_5based",
    "created_at",
    "updated_at",
];

/// The columns sorted by an expression of their own (counts, and another table's name).
const SORTED_BY_QUERY: &[&str] = &[
    "seasons_count",
    "episodes_count",
    "failovers_count",
    "probe_enabled_episodes_count",
    "probed_episodes_count",
    "probe_failed_episodes_count",
    "category",
    "playlist",
];

/// The columns searched as they are.
const SEARCHABLE: &[&str] = &["name", "genre", "release_date", "rating"];

#[derive(Page)]
#[page("series/Index")]
pub struct Index {
    subheading: String,
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct SeriesQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    status: Option<String>,
    ids: Option<String>,
    probe: Option<String>,
    /// A custom playlist's Custom Category filter.
    custom_group: Option<String>,
}

impl SeriesQuery {
    /// The tab picked (`activeTab`).
    pub(in crate::http::handlers::ui) fn active_tab(&self) -> Option<&str> {
        self.active_tab.as_deref()
    }

    pub(in crate::http::handlers::ui) fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// The user's series.
pub(super) fn owned(user: &User) -> db::Builder<Series> {
    Series::query().filter(Series::user_id.eq(user.id))
}

/// The user's series.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Series> {
    owned(user).filter(Series::id.eq(id)).first().await?.or_abort(404)
}

/// The series.
pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<SeriesQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let root_url = crate::http::base_url::root_url(&request);
    let table = table_in(&user, &query, &root_url, None, None, false, None).await?;
    Ok(Index {
        subheading: lang::get(
            "Only enabled series will be automatically updated on Source sync, this includes fetching episodes and metadata. You can also manually sync series to update episodes and metadata.",
        ),
        table,
    }
    .render())
}

/// `Str::limit($plot, 200)`.
fn plot(series: &Series) -> Option<String> {
    let plot = super::channels::limit(series.plot.as_deref().unwrap_or_default(), 200);
    (!plot.is_empty()).then_some(plot)
}

/// The TMDB/TVDB column's tooltip: the IDs there are, or that there are none.
fn ids_tooltip(series: &Series) -> Option<String> {
    let (tmdb, tvdb, imdb) = series.movie_db_ids();
    let text = |id: Option<serde_json::Value>| {
        id.map(|id| crate::support::json::to_string(&id))
            .filter(|id| !id.is_empty() && id != "0")
    };
    let mut parts = Vec::new();
    if let Some(tmdb) = tmdb.filter(|id| *id != 0) {
        parts.push(format!("TMDB: {tmdb}"));
    }
    if let Some(tvdb) = text(tvdb) {
        parts.push(format!("TVDB: {tvdb}"));
    }
    if let Some(imdb) = text(imdb) {
        parts.push(format!("IMDB: {imdb}"));
    }
    (!parts.is_empty()).then(|| parts.join(" | "))
}

/// The table (`ListSeries::getTabs()` and `SeriesResource::table()`).
/// A category's series (`SeriesRelationManager`, `setupTable($table, $categoryId)`): no tabs
/// or header actions, and no category or playlist column.
pub(in crate::http::handlers::ui::content) async fn category_table(
    user: &User,
    category: i64,
    query: &SeriesQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, Some(category), None, false, None).await
}

/// A media server's series (`SeriesRelationManager` on an integration): its playlist's
/// series, without the playlist column, tabs or the page's header actions.
pub(in crate::http::handlers::ui) async fn playlist_table(
    user: &User,
    playlist_id: i64,
    query: &SeriesQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, Some(playlist_id), false, None).await
}

/// The AIOStreams-added titles of a playlist (`AioStreamsSeriesRelationManager`): its custom
/// ones, newest first.
pub(in crate::http::handlers::ui) async fn aio_table(
    user: &User,
    playlist_id: i64,
    query: &SeriesQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, Some(playlist_id), true, None).await
}

/// A custom playlist's series (`SeriesRelationManager`), with the category and playlist
/// columns, the pivot's sort order and the relation's actions.
pub(in crate::http::handlers::ui) async fn custom_playlist_table(
    user: &User,
    scope: &CustomScope,
    query: &SeriesQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, None, false, Some(scope)).await
}

/// The table, on its playlist's tab, or one category's, playlist's or custom playlist's.
/// Which series a table lists: a category's, a media server's playlist's (or its
/// AIOStreams-added titles), a custom playlist's, else a playlist tab's.
pub(in crate::http::handlers::ui::content) struct Listed<'a> {
    pub category: Option<i64>,
    pub playlist: Option<i64>,
    pub aio: bool,
    pub custom: Option<&'a CustomScope>,
}

/// The series a table lists, narrowed by its tab, filters and search, in its default order: the
/// page's rows before paging, and the rows a bulk action on Select all takes.
pub(in crate::http::handlers::ui::content) fn matching(
    user: &User,
    query: &SeriesQuery,
    listed: &Listed<'_>,
    active_tab: &str,
) -> db::Builder<Series> {
    let mut records = match listed.custom {
        Some(scope) => scope.filtered(scope.ordered(scope.members(owned(user))), query.custom_group.as_deref()),
        None => owned(user).order_by(if listed.aio {
            Series::created_at.desc()
        } else {
            Series::sort.asc()
        }),
    };
    if listed.aio {
        records = records.filter(Series::is_custom.eq(true));
    }
    if let Some(playlist_id) = active_tab
        .strip_prefix("playlist_")
        .and_then(|id| id.parse::<i64>().ok())
    {
        records = records.filter(Series::playlist_id.eq(playlist_id));
    }
    if let Some(category) = listed.category {
        records = records.filter(Series::category_id.eq(category));
    }
    if let Some(playlist_id) = listed.playlist {
        records = records.filter(Series::playlist_id.eq(playlist_id));
    }
    records = filtered(records, query);
    if let Some(search) = query.table().search() {
        let mut terms: Vec<db::Condition> = SEARCHABLE.iter().map(|column| col(*column).contains(search)).collect();
        if let Some(scope) = listed.custom {
            terms.push(scope.searched(search));
        }
        records = records.filter(db::any(terms));
    }
    records
}

async fn table_in(
    user: &User,
    query: &SeriesQuery,
    root_url: &str,
    category: Option<i64>,
    playlist: Option<i64>,
    aio: bool,
    custom: Option<&CustomScope>,
) -> laravel::Result<Table> {
    let playlists = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?;
    let mut tabs = Vec::with_capacity(playlists.len() + 1);
    let mut total = 0;
    // A category's series draw no tabs
    for playlist in playlists
        .iter()
        .filter(|_| category.is_none() && playlist.is_none() && custom.is_none())
    {
        let count = owned(user).filter(Series::playlist_id.eq(playlist.id)).count().await? as i64;
        total += count;
        tabs.push(TableTab::new(
            &format!("playlist_{}", playlist.id),
            &playlist.name,
            None,
            Some(count),
        ));
    }
    tabs.insert(0, TableTab::new("all", &lang::get("All Sources"), None, Some(total)));
    if category.is_some() || playlist.is_some() || custom.is_some() {
        tabs.clear();
    }
    let active_tab = match category.or(playlist) {
        Some(_) => "all".to_owned(),
        // The custom playlist's tabs are the edit page's relations
        None if custom.is_some() => "all".to_owned(),
        None => query
            .active_tab
            .clone()
            .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
            .unwrap_or_else(|| "all".to_owned()),
    };

    let mut filters = filters(query);
    if let Some(scope) = custom {
        filters.push(scope.filter(query.custom_group.clone()).await?);
    }
    let listed = Listed {
        category,
        playlist,
        aio,
        custom,
    };
    let mut records = matching(user, query, &listed, &active_tab)
        .with(Series::playlist)
        .with(Series::category)
        .with_count((
            Series::seasons,
            Series::episodes,
            Series::failovers,
            Series::probe_enabled_episodes,
            Series::probed_episodes,
            Series::probe_failed_episodes,
        ));
    let mut page_query = query.table();
    page_query.search = None;
    let mut sortable = [SORTABLE, SORTED_BY_QUERY].concat();
    if custom.is_some() {
        sortable.push("custom_group");
    }
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref() {
        let asc = sort.direction == resource::Direction::Asc;
        let by_pivot = custom.and_then(|scope| scope.sorted(records.clone().unordered(), &sort.column, asc));
        if let Some(by_pivot) = by_pivot {
            records = by_pivot;
            page_query.sort = None;
        } else if SORTED_BY_QUERY.contains(&sort.column.as_str()) {
            records = sorted(records.unordered(), &sort.column, sort.direction);
            page_query.sort = None;
        }
    }
    let (records, plain_sort, pagination) = resource::paginate(records, &page_query, &[], SORTABLE, "id").await?;
    let sort = sort.or(plain_sort);

    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let environment = Environment::new(root_url.to_owned(), settings.clone());
    let logos = Logos {
        environment: &environment,
    };

    let memberships = match custom {
        Some(scope) => {
            let ids: Vec<i64> = records.iter().map(|series| series.id).collect();
            scope.memberships(&ids).await?
        }
        None => std::collections::HashMap::new(),
    };

    let caching = crate::proxy::cached::is_enabled(&GeneralSettings::load().await?);
    let seasons = if caching {
        let ids: Vec<i64> = records.iter().map(|series| series.id).collect();
        actions::season_choices(&ids).await?
    } else {
        Default::default()
    };
    let mut rows = Vec::with_capacity(records.len());
    for series in &records {
        let mut offered = vec![
            "move",
            "fetch_tmdb_ids",
            "manual_tmdb_search",
            "process",
            "sync",
            "probe",
        ];
        if caching && series.playlist_id.is_some() {
            offered.extend(["cache_seasons", "cache_all_episodes"]);
        }
        offered.extend(["delete", "edit", "view"]);
        let playlist = series.playlist.as_ref();
        let auto_sorted = !series.is_custom.unwrap_or(false) && playlist.is_some_and(|playlist| playlist.auto_sort);
        let ids = ids_tooltip(series);
        let probe_enabled = series.probe_enabled_episodes.count() as i64;
        let probed = series.probed_episodes.count() as i64;
        let failed = series.probe_failed_episodes.count() as i64;
        let mut row = Row::new(series.id.to_string())
            .cell("cover", logos.series_logo_url(series).await?)
            .cell("name", series.name.clone())
            .cell(
                "dvr_source",
                (series.import_batch_no.as_deref() == Some("dvr")).then(|| lang::get("DVR")),
            )
            .cell("sort", series.sort.as_ref().map(|sort| decimal(sort).to_string()))
            .placeholder("sort", lang::get("Sort Order"))
            .tooltip(
                "sort",
                if auto_sorted {
                    "Source auto-sort enabled; any changes will be overwritten on next sync"
                } else {
                    "Channel sort order"
                },
            )
            .cell("enabled", series.enabled.unwrap_or(false))
            .cell("has_metadata", if ids.is_some() { "yes" } else { "no" })
            .tooltip(
                "has_metadata",
                ids.unwrap_or_else(|| "No TMDB/TVDB/IMDB IDs available".to_owned()),
            )
            .cell("seasons_count", series.seasons.count() as i64)
            .cell("episodes_count", series.episodes.count() as i64)
            .cell("failovers_count", series.failovers.count() as i64)
            .cell("probe_enabled_episodes_count", probe_enabled)
            .cell("probed_episodes_count", probed)
            .cell("probe_failed_episodes_count", failed)
            .cell(
                "category",
                series.category.as_ref().and_then(|category| category.name.clone()),
            )
            .cell("genre", series.genre.clone())
            .cell("youtube_trailer", series.youtube_trailer.clone())
            .placeholder("youtube_trailer", lang::get("No trailer ID set."))
            .cell("release_date", series.release_date.clone())
            .cell("rating", series.rating.clone())
            .cell(
                "rating_5based",
                series.rating_5based.map(crate::support::numbers::float_to_string),
            )
            .cell("playlist", playlist.map(|playlist| playlist.name.clone()))
            .cell("created_at", formatted(series.created_at))
            .cell("updated_at", formatted(series.updated_at))
            .actions(&offered)
            .value(
                "tmdb_id",
                super::tmdb::manual_search_value(
                    series.name.as_deref().unwrap_or_default(),
                    series
                        .release_date
                        .as_deref()
                        .and_then(|date| date.get(..4))
                        .and_then(|year| year.parse().ok()),
                    &[
                        ("tmdb", series.tmdb_id.as_deref()),
                        ("tvdb", series.tvdb_id.as_deref()),
                        ("imdb", series.imdb_id.as_deref()),
                    ],
                ),
            );
        if caching && series.playlist_id.is_some() {
            let name = series.name.clone().unwrap_or_default();
            row = row
                .action(actions::cache_seasons_action(
                    "{key}",
                    &name,
                    seasons.get(&series.id).cloned().unwrap_or_default(),
                ))
                .action(actions::cache_all_action(&name));
            // `hasEpisodesToCache()`
            if series.episodes.count() == 0 {
                row = row.disable("cache_seasons").disable("cache_all_episodes");
            }
        }
        if let Some(plot) = plot(series) {
            row = row.description("name", plot);
        }
        if series.import_batch_no.as_deref() == Some("dvr") {
            row = row.tooltip("dvr_source", lang::get("Added to the library from a DVR recording"));
        }
        if let Some(scope) = custom {
            row = scope.row(
                row,
                memberships.get(&series.id),
                series.sort.as_ref().map(|sort| decimal(sort).to_string()),
                None,
            );
        }
        rows.push(row);
    }

    let playlist_choices: Vec<(String, String)> = playlists
        .iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name.clone()))
        .collect();
    let xtream_choices: Vec<(String, String)> = playlists
        .iter()
        .filter(|playlist| playlist.xtream)
        .map(|playlist| (playlist.id.to_string(), playlist.name.clone()))
        .collect();
    let scoped = category.is_some() || playlist.is_some();
    let mut columns = match custom {
        Some(scope) => scope.columns(columns()),
        None => columns(),
    };
    if category.is_some() {
        columns.retain(|column| column.name != "category" && column.name != "playlist");
    }
    if playlist.is_some() {
        columns.retain(|column| column.name != "playlist");
    }
    Ok(Table {
        active_tab: (!scoped && custom.is_none()).then_some(active_tab),
        tabs,
        columns,
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: if let Some(scope) = custom {
            scope.header_actions()
        } else if scoped {
            Vec::new()
        } else {
            header_actions(user, &playlist_choices, &xtream_choices).await?
        },
        row_actions: custom
            .map(|scope| scope.detach_action())
            .into_iter()
            .chain(actions::row_actions())
            .collect(),
        bulk_actions: match custom {
            Some(scope) => scope.bulk_actions(actions::bulk_actions(user).await?).await?,
            None => actions::bulk_actions(user).await?,
        },
        empty: "No series".to_owned(),
        record_action: None,
        poll: None,
        select_all: Some(super::selection::Scope::series(&listed)),
        filters,
    })
}

fn columns() -> Vec<Column> {
    let cells = format!("{PATH}/{{key}}/cells");
    let flags = format!("{PATH}/{{key}}/flags");
    vec![
        Column::image("cover", "Cover").image_height(super::vods::POSTER_HEIGHT),
        Column::text("name", "Name").sortable(),
        Column::badge("dvr_source", "Source").colors(&[("DVR", Tone::Danger)]),
        Column::text_input("sort", "Sort Order", &cells).sortable().toggleable(),
        Column::toggle("enabled", "Enabled", &flags).sortable().toggleable(),
        Column::icon(
            "has_metadata",
            "TMDB/TVDB",
            &[
                ("yes", Icon::CircleCheck, Tone::Success),
                ("no", Icon::CircleMinus, Tone::Gray),
            ],
        )
        .toggleable(),
        Column::badge("seasons_count", "Seasons").sortable().toggleable(),
        Column::badge("episodes_count", "Episodes").sortable().toggleable(),
        Column::badge("failovers_count", "Failovers")
            .tooltip("Linked failover series")
            .sortable()
            .hidden(),
        Column::badge("probe_enabled_episodes_count", "Probe Enabled")
            .tooltip("Episodes with probing enabled")
            .sortable()
            .toggleable(),
        Column::badge("probed_episodes_count", "Probed")
            .tooltip("Episodes successfully probed (with stream info)")
            .sortable()
            .toggleable(),
        Column::badge("probe_failed_episodes_count", "Probe Failed")
            .tooltip("Episodes where probe ran but returned no stream info")
            .sortable()
            .toggleable(),
        Column::badge("category", "Category").sortable(),
        Column::text("genre", "Genre"),
        Column::text("youtube_trailer", "YouTube Trailer"),
        Column::text("release_date", "Release date").sortable(),
        Column::badge("rating", "Rating"),
        Column::badge("rating_5based", "Rating 5based").sortable(),
        Column::text("playlist", "Playlist").sortable(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]
}

/// The status tabs (`status-tabs`) and `getTableFilters()`'s toggles, as selects.
fn filters(query: &SeriesQuery) -> Vec<TableFilter> {
    vec![
        TableFilter::new(
            "status",
            "Status",
            vec![Choice::new("enabled", "Enabled"), Choice::new("disabled", "Disabled")],
            query.status.clone(),
        ),
        TableFilter::new(
            "ids",
            "TMDB/TVDB",
            vec![
                Choice::new("has_metadata", "Has TMDB/TVDB/IMDB ID"),
                Choice::new("missing_metadata", "Missing TMDB/TVDB/IMDB ID"),
            ],
            query.ids.clone(),
        ),
        TableFilter::new(
            "probe",
            "Probe",
            vec![
                Choice::new("probe_enabled", "Probe enabled"),
                Choice::new("probed", "Probed"),
                Choice::new("probe_failed", "Probe failed"),
                Choice::new("not_probed", "Not probed"),
            ],
            query.probe.clone(),
        ),
    ]
}

/// The filters' queries. Raw where a JSON column's key is compared, which the builder doesn't
/// express.
fn filtered(mut records: db::Builder<Series>, query: &SeriesQuery) -> db::Builder<Series> {
    match query.status.as_deref() {
        Some("enabled") => records = records.filter(Series::enabled.eq(true)),
        Some("disabled") => records = records.filter(Series::enabled.eq(false)),
        _ => {}
    }
    match query.ids.as_deref() {
        // `scopeHasSeriesId()`: a key's value, not its presence (#1645)
        Some("has_metadata") => {
            records = records.filter(db::raw!(
                "(tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL OR imdb_id IS NOT NULL \
                 OR (metadata::jsonb->>'tmdb_id' IS NOT NULL AND metadata::jsonb->>'tmdb_id' != '') \
                 OR (metadata::jsonb->>'tmdb' IS NOT NULL AND metadata::jsonb->>'tmdb' != '') \
                 OR (metadata::jsonb->>'tvdb_id' IS NOT NULL AND metadata::jsonb->>'tvdb_id' != '') \
                 OR (metadata::jsonb->>'tvdb' IS NOT NULL AND metadata::jsonb->>'tvdb' != '') \
                 OR (metadata::jsonb->>'imdb_id' IS NOT NULL AND metadata::jsonb->>'imdb_id' != '') \
                 OR (metadata::jsonb->>'imdb' IS NOT NULL AND metadata::jsonb->>'imdb' != ''))"
            ));
        }
        // `scopeMissingSeriesId()`, its exact negation
        Some("missing_metadata") => {
            records = records
                .filter(Series::tmdb_id.is_null())
                .filter(Series::tvdb_id.is_null())
                .filter(Series::imdb_id.is_null())
                .filter(db::raw!(
                    "(metadata IS NULL OR ((metadata::jsonb->>'tmdb_id' IS NULL OR metadata::jsonb->>'tmdb_id' = '') \
                     AND (metadata::jsonb->>'tmdb' IS NULL OR metadata::jsonb->>'tmdb' = '') \
                     AND (metadata::jsonb->>'tvdb_id' IS NULL OR metadata::jsonb->>'tvdb_id' = '') \
                     AND (metadata::jsonb->>'tvdb' IS NULL OR metadata::jsonb->>'tvdb' = '') \
                     AND (metadata::jsonb->>'imdb_id' IS NULL OR metadata::jsonb->>'imdb_id' = '') \
                     AND (metadata::jsonb->>'imdb' IS NULL OR metadata::jsonb->>'imdb' = '')))"
                ));
        }
        _ => {}
    }
    match query.probe.as_deref() {
        Some("probe_enabled") => records = records.has(Series::probe_enabled_episodes),
        Some("probed") => records = records.has(Series::probed_episodes),
        Some("probe_failed") => records = records.has(Series::probe_failed_episodes),
        Some("not_probed") => {
            records = records.doesnt_have_where(
                Series::episodes,
                crate::models::Episode::stream_stats_probed_at.is_not_null(),
            );
        }
        _ => {}
    }
    records
}

/// The count columns' and the category's and playlist's order. Raw where the order is
/// another table's column.
fn sorted(records: db::Builder<Series>, column: &str, direction: resource::Direction) -> db::Builder<Series> {
    let asc = direction == resource::Direction::Asc;
    let count = match column {
        "seasons_count" => Some(Series::seasons.count()),
        "episodes_count" => Some(Series::episodes.count()),
        "failovers_count" => Some(Series::failovers.count()),
        "probe_enabled_episodes_count" => Some(Series::probe_enabled_episodes.count()),
        "probed_episodes_count" => Some(Series::probed_episodes.count()),
        "probe_failed_episodes_count" => Some(Series::probe_failed_episodes.count()),
        _ => None,
    };
    if let Some(count) = count {
        return records.order_by(if asc { count.asc() } else { count.desc() });
    }
    let expression = if column == "category" {
        db::raw!("(SELECT categories.name FROM categories WHERE categories.id = series.category_id)")
    } else {
        db::raw!("(SELECT playlists.name FROM playlists WHERE playlists.id = series.playlist_id)")
    };
    records.order_by(if asc { expression.asc() } else { expression.desc() })
}

/// "All Sources" (on), else one playlist.
fn scope_fields(action: Action, help: &str, playlist_help: &str, playlists: &[(String, String)]) -> Action {
    action
        .field(Field::toggle("all_playlists", "All Sources").on().help(help))
        .field(
            Field::select("playlist", "Playlist", playlists.to_vec())
                .visible_when_equals("all_playlists", false)
                .help(playlist_help),
        )
        .rules_from::<PlaylistForm>()
}

/// `getHeaderActions()`'s menu: Merge and Unmerge Series, Fetch Provider Metadata, Fetch TMDB
/// Metadata, Sync Series .strm files, Sort by Date, and Find & Replace, then "Add Series" while
/// the user has an Xtream source.
async fn header_actions(
    user: &User,
    playlists: &[(String, String)],
    xtream_sources: &[(String, String)],
) -> laravel::Result<Vec<Action>> {
    const ALL_HELP: &str = "Fetch metadata for all enabled Source Series? If disabled, it will only be fetched for Series of the selected Source.";
    let actions = vec![
        merge::merge_action(
            user,
            format!("{PATH}/merge"),
            Content::Series,
            &lang::get(
                "Link the same series across sources, then link their episodes as failovers. Series are matched by TMDB ID (or TVDB ID when TMDB is missing), and episodes by TMDB ID or season and episode number.",
            ),
        )
        .await?,
        merge::unmerge_action(user, format!("{PATH}/unmerge"), Content::Series).await?,
        scope_fields(
            Action::post("process", "Fetch Provider Metadata", format!("{PATH}/process-metadata"))
                .icon(Icon::Download)
                .confirm(
                    "Fetch Provider Metadata",
                    Some("Process now? This will fetch all episodes and seasons for the enabled series."),
                    "Yes, process now",
                )
                .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                    "Overwrite existing metadata? Episodes and seasons will always be fetched/updated.",
                )),
            ALL_HELP,
            "Select the Source you would like to fetch Series metadata for.",
            playlists,
        ),
        scope_fields(
            Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", format!("{PATH}/fetch-tmdb"))
                .icon(Icon::Search)
                .confirm(
                    "Fetch TMDB Metadata",
                    Some("Search TMDB for matching TV series and fetch full metadata (plot, artwork, cast, genres, seasons and episodes) plus TMDB, TVDB and IMDB IDs? This also enables Trash Guides compatibility for Sonarr."),
                    "Yes, fetch metadata now",
                )
                .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                    "Overwrite existing TMDB metadata? If disabled, only series missing metadata are fetched.",
                )),
            ALL_HELP,
            "Select the Source you would like to fetch TMDB IDs for.",
            playlists,
        ),
        scope_fields(
            Action::post("sync", "Sync Series .strm files", format!("{PATH}/sync-strm"))
                .icon(Icon::FileDown)
                .confirm(
                    "Sync Series .strm files",
                    Some("Sync .strm files now? This will generate .strm files for enabled series."),
                    "Yes, sync now",
                ),
            "Sync stream files for all enabled Source Series? If disabled, it will only sync for Series of the selected Source.",
            "Select the Source you would like to sync Series stream files for.",
            playlists,
        ),
        // `SortSeriesByDateAction::forPlaylist()`
        Action::post("sort_release_date", "Sort by Date", format!("{PATH}/sort-date"))
            .icon(Icon::CalendarDays)
            .confirm(
                "Sort by Date",
                Some("Sort all Series in the selected source by date? This will update the sort order within each category."),
                "Yes, sort now",
            )
            // One source only: `playlist`'s `required_if` reads the toggle the other actions draw
            .field(Field::hidden("all_playlists", serde_json::Value::Bool(false)))
            .field(
                Field::select("playlist", "Playlist", playlists.to_vec())
                    .help("Select the Source you would like to sort Series by date for."),
            )
            .field(
                Field::select(
                    "column",
                    "Sort By",
                    [
                        ("release_date".to_owned(), "Release Date".to_owned()),
                        ("recent_activity".to_owned(), "Most Recent Activity".to_owned()),
                    ],
                )
                .default("release_date")
                .help("Most Recent Activity orders series by their latest released episode, falling back to the series release date."),
            )
            .field(
                Field::select(
                    "sort",
                    "Sort Order",
                    [
                        ("DESC".to_owned(), "Newest first (2026 to 1950)".to_owned()),
                        ("ASC".to_owned(), "Oldest first (1950 to 2026)".to_owned()),
                    ],
                )
                .default("DESC"),
            )
            .rules_from::<PlaylistForm>(),
        find_replace::series_header_action(user, &format!("{PATH}/find-replace"), &format!("{PATH}/search")).await?,
    ];
    let mut header = vec![Action::group("actions", "Actions", actions)];
    if !xtream_sources.is_empty() {
        header.push(add::action(xtream_sources));
    }
    Ok(header)
}

/// "Merge Series" (`MergeItems` with `MergeEpisodes`).
pub async fn merge(user: Authenticated<User>, Valid(input): Valid<MergeForm>) -> laravel::Result<Redirect> {
    merge::merge(&user, &input, Content::Series, None).await?;
    toast(
        "success",
        "Episode merge started",
        Some(&lang::get(
            "Merging series episodes in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Unmerge Series" (`UnmergeItems` with `UnmergeEpisodes`).
pub async fn unmerge(user: Authenticated<User>, Valid(input): Valid<UnmergePlaylistForm>) -> laravel::Result<Redirect> {
    merge::unmerge(&user, &input, Content::Series).await?;
    toast(
        "success",
        "Episode unmerge started",
        Some(&lang::get(
            "Unmerging episodes in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// What the header's playlist actions post.
#[laravel::input]
#[validate(anyone)]
pub struct PlaylistForm {
    #[serde(default)]
    all_playlists: bool,
    #[validate(required_if(all_playlists, false).message("The :attribute field is required."), label = "Playlist")]
    playlist: Option<String>,
    #[serde(default)]
    overwrite_existing: bool,
    // Sort by Date's, required when sent (a request without them sorts by release date, newest first)
    #[validate(required, one_of(["release_date", "recent_activity"]), label = "Sort By")]
    column: Sometimes<Option<String>>,
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: Sometimes<Option<String>>,
}

impl PlaylistForm {
    /// The picked playlist, the user's own (required).
    async fn playlist(&self, user: &User) -> laravel::Result<Playlist> {
        let Some(id) = self.playlist.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
            laravel::validation::invalid!(playlist => lang::trans(
                "The :attribute field is required.",
                &[("attribute", &lang::get("Playlist"))],
            ));
        };
        Playlist::query()
            .filter(Playlist::user_id.eq(user.id))
            .filter(Playlist::id.eq(id))
            .first()
            .await?
            .or_abort(404)
    }

    /// None for "All Sources", else the picked playlist's id.
    async fn scope(&self, user: &User) -> laravel::Result<Option<i64>> {
        if self.all_playlists {
            return Ok(None);
        }
        Ok(Some(self.playlist(user).await?.id))
    }
}

/// "Fetch Provider Metadata" (`ProcessSeries`).
pub async fn process_metadata(
    user: Authenticated<User>,
    Valid(input): Valid<PlaylistForm>,
) -> laravel::Result<Redirect> {
    let playlist_id = input.scope(&user).await?;
    ProcessSeriesMetadata {
        series_ids: None,
        playlist_id,
        all_playlists: input.all_playlists,
        user_id: Some(user.id),
        notify: true,
        overwrite_existing: input.overwrite_existing,
        sync_stream_files: Some(true),
        import: false,
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Series are being processed",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Fetch TMDB Metadata" (`FetchTmdbMetadata`, scope `all` or `playlist`).
pub async fn fetch_tmdb(user: Authenticated<User>, Valid(input): Valid<PlaylistForm>) -> laravel::Result<Redirect> {
    if !super::tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let playlist_id = input.scope(&user).await?;
    let mut series = owned(&user).filter(Series::enabled.eq(true));
    if let Some(playlist_id) = playlist_id {
        series = series.filter(Series::playlist_id.eq(playlist_id));
    }
    let count = series.count().await?;
    if count == 0 {
        toast(
            "warning",
            "No series found",
            Some(&lang::get("No enabled series found matching the criteria.")),
        )?;
        return Ok(Redirect::back());
    }
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope: crate::media::tmdb::scope::Scope {
                series_playlist_id: playlist_id,
                all_series_playlists: playlist_id.is_none(),
                ..Default::default()
            },
            overwrite_existing: input.overwrite_existing,
            user_id: Some(user.id),
            ..TmdbLookup::default()
        })],
    }
    .dispatch()
    .await?;
    toast(
        "success",
        &format!("Fetching TMDB/TVDB IDs for {count} series"),
        Some(&lang::get(
            "The TMDB metadata fetch has been started. You will be notified when it is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Sync Series .strm files" (`SyncSeriesStrm`).
pub async fn sync_strm(user: Authenticated<User>, Valid(input): Valid<PlaylistForm>) -> laravel::Result<Redirect> {
    let playlist_id = input.scope(&user).await?;
    RunFollowUps {
        steps: vec![FollowUp::SeriesStrm(StrmScope {
            playlist_id,
            all_playlists: input.all_playlists,
            user_id: Some(user.id),
            ..StrmScope::default()
        })],
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Series .strm files are being synced",
        Some(&lang::get("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Sort by Date" over a playlist (`SortSeriesByDateAction::forPlaylist()`).
pub async fn sort_date(user: Authenticated<User>, Valid(input): Valid<PlaylistForm>) -> laravel::Result<Redirect> {
    let playlist = input.playlist(&user).await?;
    let column = input
        .column
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "release_date".to_owned());
    let direction = input
        .sort
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "DESC".to_owned());
    rules::sort_playlist_series(playlist.id, &direction, &column).await?;
    let recent = column == "recent_activity";
    toast(
        "success",
        if recent {
            "Series Sorted by Most Recent Activity"
        } else {
            "Series Sorted by Release Date"
        },
        Some(&lang::get(if recent {
            "Series have been sorted by most recent activity across the source."
        } else {
            "Series have been sorted by release date across the source."
        })),
    )?;
    Ok(Redirect::back())
}

/// What the series Find & Replace posts.
#[laravel::input]
#[validate(anyone)]
pub struct FindReplaceForm {
    #[serde(default)]
    all_series: bool,
    #[serde(default)]
    #[validate(required_if(all_series, false).message("The :attribute field is required."), label = "Series")]
    series: Vec<String>,
    #[validate(required, one_of(["name", "genre", "plot"]), label = "Column to modify")]
    column: Option<String>,
}

/// "Find & Replace" (`FindReplaceSeries` with `SeriesFindAndReplace`).
pub async fn find_replace(
    user: Authenticated<User>,
    ValidAll((input, pattern), _): ValidAll<(FindReplaceForm, Pattern)>,
) -> laravel::Result<Redirect> {
    let series_id = if input.all_series {
        None
    } else {
        let Some(id) = input.series.first().and_then(|id| id.parse::<i64>().ok()) else {
            laravel::validation::invalid!(series => lang::trans(
                "The :attribute field is required.",
                &[("attribute", &lang::get("Series"))],
            ));
        };
        Some(find(&user, id).await?.id)
    };
    find_replace::queue(
        &user,
        "SeriesFindAndReplace",
        Options {
            target: "series".to_owned(),
            reset: false,
            column: input.column.clone(),
            use_regex: pattern.use_regex,
            find_replace: pattern.find(),
            replace_with: pattern.replacement(),
            scope: Scope {
                user_id: Some(user.id),
                series_id,
                ..Scope::default()
            },
        },
    )
    .await?;
    find_replace::started()?;
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct SeriesSearch {
    search: Option<String>,
}

/// The series the Find & Replace may pick, found by name.
pub async fn search(
    user: Authenticated<User>,
    Query(query): Query<SeriesSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let mut series = owned(&user).order_by(Series::name.asc()).limit(50);
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
    {
        series = series.filter(col("name").contains(search));
    }
    Ok(Json(
        series
            .get()
            .await?
            .into_iter()
            .map(|series| Choice::new(&series.id.to_string(), series.name.as_deref().unwrap_or_default()))
            .collect(),
    ))
}

/// The sort order cell (`TextInputColumn` with `min:0`); an emptied one saves null.
#[laravel::input]
#[validate(anyone)]
pub struct Cells {
    sort: Sometimes<Option<String>>,
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    if let Sometimes::Present(sort) = input.sort {
        let sort = match sort.filter(|sort| !sort.is_empty()) {
            None => None,
            Some(sort) => match super::channels::numeric(&sort, "Sort Order", true) {
                Ok(sort) => Some(sort),
                Err(message) => laravel::validation::invalid!(sort => message),
            },
        };
        if sort != series.sort.as_ref().map(decimal) {
            Series::query()
                .filter(Series::id.eq(series.id))
                .update_values(
                    db::Values::new()
                        .set("sort", sort)
                        .set("updated_at", fresh_timestamp().await?),
                )
                .await?;
        }
    }
    Ok(Redirect::back())
}

/// The enabled switch (`ToggleColumn`).
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let series = find(&user, id).await?;
    if let Some(enabled) = input.enabled
        && series.enabled != Some(enabled)
    {
        Series::query()
            .filter(Series::id.eq(series.id))
            .update_values(
                db::Values::new()
                    .set("enabled", enabled)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(Redirect::back())
}
