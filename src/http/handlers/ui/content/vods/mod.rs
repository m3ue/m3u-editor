//! VOD (`VodResource`): the user's VOD channels, one tab per playlist, with their editable
//! cells and switches, the status, metadata, TMDB, EPG and probe filters, and the header's
//! merge, metadata, .strm sync, release date sort and Find & Replace actions.

pub(super) mod actions;
pub(super) mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use super::channels::{
    Cells, Flags, LogoType, channel_number_label, limit, scoped_columns, stats_empty, status_filtered, status_tabs,
    update_cells, update_flags, update_logo_type,
};
use super::custom_playlist::CustomScope;
use super::find_replace;
use super::import_export;
use super::merge::{self, Content, MergeForm, UnmergePlaylistForm};
use crate::http::handlers::ui::resource::list::since;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Tone, Variant, toast,
};
use crate::jobs::{ProcessVodMetadata, RunFollowUps};
use crate::media::logos::Logos;
use crate::models::{Channel, OutputCustomPlaylist, Playlist, User};
use crate::playlist::follow_ups::{FollowUp, StrmScope, TmdbLookup};
use crate::playlist::groups::decimal;
use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};
use laravel::lang;

const PATH: &str = "/vods";

/// The columns sorted as they are.
const SORTABLE: &[&str] = &[
    "sort",
    "enabled",
    "can_merge",
    "probe_enabled",
    "stream_stats_probed_at",
    "channel",
    "shift",
    "group",
    "tvg_shift",
    "logo_type",
    "lang",
    "country",
    "stream_id",
    "title",
    "name",
    "url",
    "created_at",
    "updated_at",
];

/// The columns sorted by an expression of their own (`sortable(query: ...)`).
const SORTED_BY_QUERY: &[&str] = &[
    "info",
    "title_custom",
    "stream_id_custom",
    "name_custom",
    "failovers_count",
    "playlist",
    "release_date",
];

/// The columns searched as they are.
const SEARCHABLE: &[&str] = &[
    "stream_id_custom",
    "title_custom",
    "name_custom",
    "url_custom",
    "group",
    "lang",
    "country",
    "stream_id",
    "title",
    "name",
    "url",
];

#[derive(Page)]
#[page("vods/Index")]
pub struct Index {
    subheading: String,
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct VodQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    status: Option<String>,
    metadata: Option<String>,
    tmdb: Option<String>,
    epg: Option<String>,
    probe: Option<String>,
    /// A custom playlist's Custom Group filter.
    custom_group: Option<String>,
}

impl VodQuery {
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

/// The user's VOD channels.
fn owned(user: &User) -> db::Builder<Channel> {
    Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_vod.eq(true))
        .filter(Channel::is_aio_failover_clone.eq(false))
}

/// The user's VOD channel.
/// The Manual TMDB Search's starting values: `title_custom ?: title ?: name`, the year (or the
/// info's release date's), and the TMDB and IMDB IDs in the info or movie data.
fn manual_search_value(channel: &Channel) -> Value {
    let filled = |value: &Option<String>| value.clone().filter(|value| !crate::support::strings::falsy(value));
    let query = filled(&channel.title_custom)
        .or_else(|| filled(&channel.title))
        .or_else(|| filled(&channel.name))
        .unwrap_or_default();
    let from = |key: &str| {
        [&channel.info, &channel.movie_data]
            .into_iter()
            .flatten()
            .find_map(|bag| match bag.get(key) {
                Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
                Some(Value::Number(number)) => Some(number.to_string()),
                _ => None,
            })
    };
    let year = channel
        .year
        .as_deref()
        .and_then(|year| year.trim().parse().ok())
        .or_else(|| from("releasedate").and_then(|date| date.get(..4).and_then(|year| year.parse().ok())));
    let (tmdb, imdb) = (from("tmdb_id"), from("imdb_id"));
    super::tmdb::manual_search_value(&query, year, &[("tmdb", tmdb.as_deref()), ("imdb", imdb.as_deref())])
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Channel> {
    owned(user).filter(Channel::id.eq(id)).first().await?.or_abort(404)
}

/// The VOD channels.
pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<VodQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let root_url = crate::http::base_url::root_url(&request);
    let table = table(&user, &query, &root_url).await?;
    Ok(Index {
        subheading: lang::get!("NOTE: VOD output order is based on: 1 Sort order, 2 Channel no. and 3 Title - in that order. You can edit your Playlist output to auto sort as well, which will define the sort order based on the playlist order."),
        table,
    }
    .render())
}

/// The Info column's description: the metadata's description, else its plot, to 200 characters.
pub(in crate::http::handlers::ui) fn info_description(channel: &Channel) -> Option<String> {
    let info = channel.info.as_ref().filter(|info| info.is_object())?;
    let description = info
        .get("description")
        .filter(|value| !value.is_null())
        .or_else(|| info.get("plot").filter(|value| !value.is_null()))
        .map(crate::support::json::to_string)
        .unwrap_or_default();
    let description = limit(&description, 200);
    (!description.is_empty()).then_some(description)
}

/// `getVodReleaseDate()`: the first of the metadata's release dates and the year that isn't null.
pub(in crate::http::handlers::ui) fn release_date(channel: &Channel) -> String {
    let field = |bag: &Option<Value>, key: &str| {
        bag.as_ref()
            .and_then(|bag| bag.get(key))
            .filter(|value| !value.is_null())
            .map(crate::support::json::to_string)
    };
    field(&channel.info, "release_date")
        .or_else(|| field(&channel.info, "releasedate"))
        .or_else(|| field(&channel.movie_data, "release_date"))
        .or_else(|| field(&channel.movie_data, "releasedate"))
        .or_else(|| channel.year.clone())
        .unwrap_or_default()
}

/// The table (`setupTable()`), on its playlist's tab (`getTabs()`).
async fn table(user: &User, query: &VodQuery, root_url: &str) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, None, false, None).await
}

/// A VOD group's channels (`VodRelationManager`): the status tabs instead of the playlists',
/// without the group and playlist columns or the page's header actions.
pub(in crate::http::handlers::ui::content) async fn group_table(
    user: &User,
    group_id: i64,
    query: &VodQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, Some(group_id), None, false, None).await
}

/// A media server's movies (`MoviesRelationManager`): its playlist's VOD channels, without the
/// playlist column, tabs or the page's header actions.
pub(in crate::http::handlers::ui) async fn playlist_table(
    user: &User,
    playlist_id: i64,
    query: &VodQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, Some(playlist_id), false, None).await
}

/// The AIOStreams-added titles of a playlist (`AioStreamsMoviesRelationManager`): its custom
/// ones, newest first.
pub(in crate::http::handlers::ui) async fn aio_table(
    user: &User,
    playlist_id: i64,
    query: &VodQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, Some(playlist_id), true, None).await
}

/// A custom playlist's VOD (`VodRelationManager`), with the group and playlist columns, the
/// pivot's cells and the relation's actions.
pub(in crate::http::handlers::ui) async fn custom_playlist_table(
    user: &User,
    scope: &CustomScope,
    query: &VodQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, None, None, false, Some(scope)).await
}

/// Which VOD a table lists: a group's, a media server's playlist's (or its AIOStreams-added
/// titles), a custom playlist's, else a playlist tab's.
pub(in crate::http::handlers::ui::content) struct Listed<'a> {
    pub group: Option<i64>,
    pub playlist: Option<i64>,
    pub aio: bool,
    pub custom: Option<&'a CustomScope>,
}

/// The VOD a table lists, narrowed by its tab, filters and search, in its default order: the
/// page's rows before paging, and the rows a bulk action on Select all takes.
pub(in crate::http::handlers::ui::content) fn matching(
    user: &User,
    query: &VodQuery,
    listed: &Listed<'_>,
    active_tab: &str,
) -> db::Builder<Channel> {
    let mut records = match listed.custom {
        Some(scope) => scope.filtered(scope.ordered(scope.members(owned(user))), query.custom_group.as_deref()),
        None => owned(user).order_by(if listed.aio {
            Channel::created_at.desc()
        } else {
            Channel::sort.asc()
        }),
    };
    if listed.aio {
        records = records.filter(Channel::is_custom.eq(true));
    }
    if let Some(group_id) = listed.group {
        records = status_filtered(records.filter(Channel::group_id.eq(group_id)), active_tab);
    } else if let Some(playlist_id) = listed.playlist {
        records = records.filter(Channel::playlist_id.eq(playlist_id));
    } else if let Some(playlist_id) = active_tab
        .strip_prefix("playlist_")
        .and_then(|id| id.parse::<i64>().ok())
    {
        records = records.filter(Channel::playlist_id.eq(playlist_id));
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
    query: &VodQuery,
    root_url: &str,
    group: Option<i64>,
    playlist: Option<i64>,
    aio: bool,
    custom: Option<&CustomScope>,
) -> laravel::Result<Table> {
    let playlists = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?;
    let (tabs, active_tab) = match group {
        // The custom playlist's tabs are the edit page's relations
        None if custom.is_some() => (Vec::new(), String::new()),
        None if playlist.is_some() => (Vec::new(), "all".to_owned()),
        Some(group_id) => {
            status_tabs(
                || owned(user).filter(Channel::group_id.eq(group_id)),
                true,
                query.active_tab.as_deref(),
            )
            .await?
        }
        None => {
            let mut tabs = Vec::with_capacity(playlists.len() + 1);
            let mut total = 0;
            for playlist in &playlists {
                let count = owned(user).filter(Channel::playlist_id.eq(playlist.id)).count().await? as i64;
                total += count;
                tabs.push(TableTab::new(
                    &format!("playlist_{}", playlist.id),
                    &playlist.name,
                    None,
                    Some(count),
                ));
            }
            tabs.insert(0, TableTab::new("all", &lang::get!("All Sources"), None, Some(total)));
            let active_tab = query
                .active_tab
                .clone()
                .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
                .unwrap_or_else(|| "all".to_owned());
            (tabs, active_tab)
        }
    };

    let mut filters = filters(query);
    if let Some(scope) = custom {
        filters.push(scope.filter(query.custom_group.clone()).await?);
    }
    let listed = Listed {
        group,
        playlist,
        aio,
        custom,
    };
    let mut records = matching(user, query, &listed, &active_tab)
        .with(Channel::playlist)
        .with_count(Channel::failovers);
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
    let timezone = app_time::timezone(Some(&settings.timezone_name()));
    let now = Timestamp::now();
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let environment = Environment::new(root_url.to_owned(), settings.clone());
    let logos = Logos {
        environment: &environment,
    };
    let custom_playlists: HashMap<i64, OutputCustomPlaylist> = OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::id.is_in(records.iter().filter_map(|channel| channel.custom_playlist_id)))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id, playlist))
        .collect();
    let proxy_column = user.can_use_proxy();
    let memberships = match custom {
        Some(scope) => {
            let ids: Vec<i64> = records.iter().map(|channel| channel.id).collect();
            scope.memberships(&ids).await?
        }
        None => HashMap::new(),
    };

    let caching = crate::proxy::cached::is_enabled(&GeneralSettings::load().await?);
    let mut rows = Vec::with_capacity(records.len());
    for channel in &records {
        let playlist = channel.playlist.as_ref();
        let custom_playlist = channel.custom_playlist_id.and_then(|id| custom_playlists.get(&id));
        let title = channel
            .title_custom
            .clone()
            .filter(|title| !title.is_empty())
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let auto_sorted = !channel.is_custom.unwrap_or(false) && playlist.is_some_and(|playlist| playlist.auto_sort);
        let aio = channel.aio_integration_id.is_some();
        let has_metadata = channel.info.as_ref().is_some_and(crate::support::json::truthy)
            || channel.movie_data.as_ref().is_some_and(crate::support::json::truthy);

        let mut row = Row::new(channel.id.to_string())
            .cell("logo", logos.channel_logo_url(channel).await?)
            .cell("info", title)
            .cell("dvr_source", channel.dvr_recording_id.map(|_| lang::get!("DVR")))
            .cell("sort", channel.sort.as_ref().map(|sort| decimal(sort).to_string()))
            .placeholder("sort", lang::get!("Sort Order"))
            .tooltip(
                "sort",
                if auto_sorted {
                    "Source auto-sort enabled; any changes will be overwritten on next sync"
                } else {
                    "Channel sort order"
                },
            )
            .cell("enabled", channel.enabled.unwrap_or(false))
            .cell("can_merge", channel.can_merge.unwrap_or(false))
            .cell("failovers_count", channel.failovers.count() as i64)
            .cell("has_metadata", if has_metadata { "yes" } else { "no" })
            .cell("probe_enabled", channel.probe_enabled)
            .cell("stream_id_custom", channel.stream_id_custom.clone())
            .placeholder("stream_id_custom", channel.stream_id.clone().unwrap_or_default())
            .cell("title_custom", channel.title_custom.clone())
            .placeholder("title_custom", channel.title.clone().unwrap_or_default())
            .cell("name_custom", channel.name_custom.clone())
            .placeholder("name_custom", channel.name.clone().unwrap_or_default())
            .cell("channel", channel_number_label(channel))
            .placeholder("channel", lang::get!("Channel No."))
            .cell("url_custom", channel.url_custom.clone())
            .placeholder("url_custom", channel.url.clone().unwrap_or_default())
            .cell("shift", channel.shift)
            .placeholder("shift", lang::get!("Time Shift"))
            .cell("group", channel.group.clone())
            .cell("tvg_shift", channel.tvg_shift.clone())
            .placeholder("tvg_shift", lang::get!("EPG Shift"))
            .cell("logo_type", channel.logo_type.clone())
            .cell("lang", channel.lang.clone())
            .cell("country", channel.country.clone())
            .cell("playlist", playlist.map(|playlist| playlist.name.clone()))
            .cell("stream_id", channel.stream_id.clone())
            .cell("title", channel.title.clone())
            .cell("name", channel.name.clone())
            .cell("url", channel.url.clone())
            .cell("release_date", release_date(channel))
            .cell("created_at", formatted(channel.created_at))
            .cell("updated_at", formatted(channel.updated_at))
            .actions(&actions::offered(channel, caching))
            .value("tmdb_id", manual_search_value(channel));
        if caching {
            // `display_title`: `??`, so an empty title still wins
            let display = channel
                .title_custom
                .clone()
                .or_else(|| channel.title.clone())
                .or_else(|| channel.name_custom.clone())
                .or_else(|| channel.name.clone())
                .unwrap_or_default();
            row = row.action(actions::cache_now_action(&display));
        }
        if let Some(description) = info_description(channel) {
            row = row.description("info", description);
        }
        if let Some(scope) = custom {
            row = scope.row(
                row,
                memberships.get(&channel.id),
                channel.sort.as_ref().map(|sort| decimal(sort).to_string()),
                channel.channel.map(|number| number.to_string()),
            );
        }
        if channel.dvr_recording_id.is_some() {
            row = row.tooltip("dvr_source", lang::get!("Added to the library from a DVR recording"));
        }
        if aio {
            row = row
                .tooltip(
                    "can_merge",
                    lang::get!("AIOStreams-added VODs use their own internal failover mechanism and cannot be merged."),
                )
                .tooltip("probe_enabled", lang::get!("AIOStreams-added VODs cannot be probed."));
        }

        // `getTmdbId()` and `getImdbId()`
        let tmdb = channel.movie_tmdb_id();
        let imdb = channel
            .movie_imdb_id()
            .map(|id| crate::support::json::to_string(&id))
            .filter(|id| !id.is_empty());
        let mut ids = Vec::new();
        if let Some(tmdb) = tmdb {
            ids.push(format!("TMDB: {tmdb}"));
        }
        if let Some(imdb) = &imdb {
            ids.push(format!("IMDB: {imdb}"));
        }
        row = row
            .cell("has_tmdb_id", if ids.is_empty() { "no" } else { "yes" })
            .tooltip(
                "has_tmdb_id",
                if ids.is_empty() {
                    "No TMDB/IMDB ID available".to_owned()
                } else {
                    ids.join(" | ")
                },
            );

        // `ProbeStatusColumn`
        let (probe, probe_tooltip) = match channel.stream_stats_probed_at {
            None => ("never", lang::get!("Not probed yet")),
            Some(at) if stats_empty(&channel.stream_stats) => (
                "failed",
                format!(
                    "{} ({})",
                    lang::get!("Probe ran but returned no stream info"),
                    since(at, now, &timezone)
                ),
            ),
            Some(at) => ("ok", format!("{} {}", lang::get!("Probed"), since(at, now, &timezone))),
        };
        row = row
            .cell("stream_stats_probed_at", probe)
            .tooltip("stream_stats_probed_at", probe_tooltip);

        if proxy_column {
            // `isProxyEnabled()`: the channel's own, else its playlist's (`getEffectivePlaylist()`)
            let enabled = channel.enable_proxy
                || match playlist {
                    Some(playlist) => playlist.enable_proxy,
                    None => custom_playlist.is_some_and(|playlist| playlist.enable_proxy),
                };
            row = row
                .cell("is_proxy_enabled", if enabled { "on" } else { "off" })
                .tooltip(
                    "is_proxy_enabled",
                    if enabled { "Proxy enabled" } else { "Proxy disabled" },
                );
        }
        rows.push(row);
    }

    let playlist_choices: Vec<(String, String)> = playlists
        .iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name.clone()))
        .collect();
    Ok(Table {
        tabs,
        active_tab: Some(active_tab),
        columns: if let Some(scope) = custom {
            scope.columns(columns(proxy_column))
        } else if playlist.is_some() {
            columns(proxy_column)
                .into_iter()
                .filter(|column| column.name != "playlist")
                .collect()
        } else {
            scoped_columns(columns(proxy_column), group.is_some())
        },
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: if let Some(scope) = custom {
            scope.header_actions()
        } else if group.is_some() || playlist.is_some() {
            Vec::new()
        } else {
            header_actions(user, &playlist_choices).await?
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
        empty: "No VOD channels".to_owned(),
        record_action: None,
        poll: None,
        select_all: Some(super::selection::Scope::vod(&listed)),
        filters,
    })
}

/// The poster's height in the Movies table.
pub(in crate::http::handlers::ui) const POSTER_HEIGHT: u16 = 96;

fn columns(proxy_column: bool) -> Vec<Column> {
    let cells = format!("{PATH}/{{key}}/cells");
    let flags = format!("{PATH}/{{key}}/flags");
    let yes_no = |icon: Icon| [("yes", icon, Tone::Success), ("no", Icon::CircleMinus, Tone::Gray)];
    let mut columns = vec![
        Column::image("logo", "Logo").image_height(POSTER_HEIGHT).toggleable(),
        Column::text("info", "Info").sortable().toggleable(),
        Column::badge("dvr_source", "Source")
            .colors(&[("DVR", Tone::Danger)])
            .toggleable(),
        Column::text_input("sort", "Sort Order", &cells).sortable().toggleable(),
        Column::toggle("enabled", "Enabled", &flags).sortable().toggleable(),
        Column::toggle("can_merge", "Merge Enabled", &flags).sortable().hidden(),
        Column::badge("failovers_count", "Failovers").sortable().toggleable(),
        Column::icon("has_metadata", "Metadata", &yes_no(Icon::CircleCheck)),
        Column::toggle("probe_enabled", "Probe Enabled", &flags)
            .sortable()
            .hidden(),
        Column::icon(
            "stream_stats_probed_at",
            "Probed",
            &[
                ("ok", Icon::CircleCheck, Tone::Success),
                ("failed", Icon::TriangleAlert, Tone::Warning),
                ("never", Icon::CircleX, Tone::Gray),
            ],
        )
        .sortable()
        .toggleable(),
    ];
    if proxy_column {
        columns.push(
            Column::icon(
                "is_proxy_enabled",
                "Proxy",
                &[
                    ("on", Icon::ShieldCheck, Tone::Success),
                    ("off", Icon::ShieldAlert, Tone::Gray),
                ],
            )
            .toggleable(),
        );
    }
    columns.extend([
        Column::icon("has_tmdb_id", "TMDB", &yes_no(Icon::CircleCheck)).toggleable(),
        Column::text_input("stream_id_custom", "ID", &cells).sortable().hidden(),
        Column::text_input("title_custom", "Title", &cells).sortable().hidden(),
        Column::text_input("name_custom", "Name", &cells)
            .sortable()
            .toggleable(),
        Column::text_input("channel", "Channel", &cells).sortable().toggleable(),
        Column::text_input("url_custom", "URL", &cells).hidden(),
        Column::text_input("shift", "Time Shift", &cells).sortable().hidden(),
        Column::badge("group", "Group").sortable().toggleable(),
        Column::text_input("tvg_shift", "EPG Shift", &cells).sortable().hidden(),
        Column::select(
            "logo_type",
            "Preferred Icon",
            format!("{PATH}/{{key}}/logo-type"),
            vec![Choice::new("channel", "Channel"), Choice::new("epg", "EPG")],
        )
        .sortable()
        .hidden(),
        Column::text("lang", "Lang").sortable().hidden(),
        Column::text("country", "Country").sortable().hidden(),
        Column::text("playlist", "Playlist").sortable().toggleable(),
        Column::text("stream_id", "Default ID").sortable().hidden(),
        Column::text("title", "Default Title").sortable().hidden(),
        Column::text("name", "Default Name").sortable().hidden(),
        Column::text("url", "Default URL").sortable().hidden(),
        Column::text("release_date", "Release Date").sortable().toggleable(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]);
    columns
}

/// The status tabs (`status-tabs`) and `getTableFilters()`'s toggles, as selects.
fn filters(query: &VodQuery) -> Vec<TableFilter> {
    vec![
        TableFilter::new(
            "status",
            "Status",
            vec![
                Choice::new("enabled", "Enabled"),
                Choice::new("disabled", "Disabled"),
                Choice::new("failover", "Failover"),
                Choice::new("custom", "Custom"),
                Choice::new("dvr", "DVR"),
            ],
            query.status.clone(),
        ),
        TableFilter::new(
            "metadata",
            "Metadata",
            vec![
                Choice::new("has_metadata", "Has metadata"),
                Choice::new("does_not_have_metadata", "Does not have metadata"),
            ],
            query.metadata.clone(),
        ),
        TableFilter::new(
            "tmdb",
            "TMDB",
            vec![
                Choice::new("has_tmdb_id", "Has TMDB/IMDB ID"),
                Choice::new("missing_tmdb_id", "Missing TMDB/IMDB ID"),
            ],
            query.tmdb.clone(),
        ),
        TableFilter::new(
            "epg",
            "EPG",
            vec![
                Choice::new("mapped", "EPG is mapped"),
                Choice::new("un_mapped", "EPG is not mapped"),
            ],
            query.epg.clone(),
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

/// The filters' queries (`modifyQueryWithActiveTab()` and the filters' `query()`). Raw where a
/// JSON column's key or text is compared, which the builder doesn't express.
fn filtered(mut records: db::Builder<Channel>, query: &VodQuery) -> db::Builder<Channel> {
    match query.status.as_deref() {
        Some("enabled") => records = records.filter(Channel::enabled.eq(true)),
        Some("disabled") => records = records.filter(Channel::enabled.eq(false)),
        Some("failover") => records = records.has(Channel::failovers),
        Some("custom") => {
            records = records
                .filter(Channel::is_custom.eq(true))
                .filter(Channel::dvr_recording_id.is_null());
        }
        Some("dvr") => records = records.filter(Channel::dvr_recording_id.is_not_null()),
        _ => {}
    }
    match query.metadata.as_deref() {
        Some("has_metadata") => {
            records = records
                .filter(Channel::info.is_not_null())
                .filter(Channel::movie_data.is_not_null());
        }
        Some("does_not_have_metadata") => {
            records = records
                .filter(Channel::info.is_null())
                .filter(Channel::movie_data.is_null());
        }
        _ => {}
    }
    match query.tmdb.as_deref() {
        // `scopeHasMovieId()`: a key's value, not its presence (#1645)
        Some("has_tmdb_id") => {
            records = records.filter(db::raw!(
                "(tmdb_id IS NOT NULL OR imdb_id IS NOT NULL \
                 OR (info::jsonb->>'tmdb_id' IS NOT NULL AND info::jsonb->>'tmdb_id' != '') \
                 OR (info::jsonb->>'tmdb' IS NOT NULL AND info::jsonb->>'tmdb' != '') \
                 OR (movie_data::jsonb->>'tmdb_id' IS NOT NULL AND movie_data::jsonb->>'tmdb_id' != '') \
                 OR (movie_data::jsonb->>'tmdb' IS NOT NULL AND movie_data::jsonb->>'tmdb' != '') \
                 OR (info::jsonb->>'imdb_id' IS NOT NULL AND info::jsonb->>'imdb_id' != '') \
                 OR (info::jsonb->>'imdb' IS NOT NULL AND info::jsonb->>'imdb' != '') \
                 OR (movie_data::jsonb->>'imdb_id' IS NOT NULL AND movie_data::jsonb->>'imdb_id' != '') \
                 OR (movie_data::jsonb->>'imdb' IS NOT NULL AND movie_data::jsonb->>'imdb' != ''))"
            ));
        }
        // `scopeMissingMovieId()`, its exact negation
        Some("missing_tmdb_id") => {
            records = records
                .filter(Channel::tmdb_id.is_null())
                .filter(Channel::imdb_id.is_null())
                .filter(db::raw!(
                    "(info IS NULL OR ((info::jsonb->>'tmdb_id' IS NULL OR info::jsonb->>'tmdb_id' = '') \
                     AND (info::jsonb->>'tmdb' IS NULL OR info::jsonb->>'tmdb' = '') \
                     AND (info::jsonb->>'imdb_id' IS NULL OR info::jsonb->>'imdb_id' = '') \
                     AND (info::jsonb->>'imdb' IS NULL OR info::jsonb->>'imdb' = '')))"
                ))
                .filter(db::raw!(
                    "(movie_data IS NULL OR ((movie_data::jsonb->>'tmdb_id' IS NULL OR movie_data::jsonb->>'tmdb_id' = '') \
                     AND (movie_data::jsonb->>'tmdb' IS NULL OR movie_data::jsonb->>'tmdb' = '') \
                     AND (movie_data::jsonb->>'imdb_id' IS NULL OR movie_data::jsonb->>'imdb_id' = '') \
                     AND (movie_data::jsonb->>'imdb' IS NULL OR movie_data::jsonb->>'imdb' = '')))"
                ));
        }
        _ => {}
    }
    match query.epg.as_deref() {
        Some("mapped") => records = records.filter(Channel::epg_channel_id.is_not_null()),
        Some("un_mapped") => records = records.filter(Channel::epg_channel_id.is_null()),
        _ => {}
    }
    match query.probe.as_deref() {
        Some("probe_enabled") => records = records.filter(Channel::probe_enabled.eq(true)),
        Some("probed") => {
            records = records
                .filter(Channel::stream_stats_probed_at.is_not_null())
                .filter(Channel::stream_stats.is_not_null())
                .filter(db::raw!("CAST(stream_stats AS TEXT) != '[]'"));
        }
        Some("probe_failed") => {
            records = records
                .filter(Channel::stream_stats_probed_at.is_not_null())
                .filter(db::any([
                    Channel::stream_stats.is_null(),
                    db::raw!("CAST(stream_stats AS TEXT) = '[]'").into(),
                ]));
        }
        Some("not_probed") => records = records.filter(Channel::stream_stats_probed_at.is_null()),
        _ => {}
    }
    records
}

/// The columns' `sortable(query: ...)`, and the playlist's name. Raw where the order is an
/// expression (or another table's column).
pub(in crate::http::handlers::ui) fn sorted(
    records: db::Builder<Channel>,
    column: &str,
    direction: resource::Direction,
) -> db::Builder<Channel> {
    let asc = direction == resource::Direction::Asc;
    let by = |records: db::Builder<Channel>, first: &str, then: &str| {
        if asc {
            records.order_by(col(first).asc()).order_by(col(then).asc())
        } else {
            records.order_by(col(first).desc()).order_by(col(then).desc())
        }
    };
    match column {
        "info" | "title_custom" => by(records, "title_custom", "title"),
        "stream_id_custom" => by(records, "stream_id_custom", "stream_id"),
        "name_custom" => by(records, "name_custom", "name"),
        "failovers_count" => records.order_by(if asc {
            Channel::failovers.count().asc()
        } else {
            Channel::failovers.count().desc()
        }),
        // `sortByVodReleaseDate()`
        "release_date" => {
            let expression = db::raw!(
                "COALESCE(NULLIF(channels.info->>'release_date', ''), NULLIF(channels.info->>'releasedate', ''), \
                 NULLIF(channels.movie_data->>'release_date', ''), NULLIF(channels.movie_data->>'releasedate', ''), \
                 channels.year::text, '')"
            );
            records.order_by(if asc { expression.asc() } else { expression.desc() })
        }
        _ => {
            let expression =
                db::raw!("(SELECT playlists.name FROM playlists WHERE playlists.id = channels.playlist_id)");
            records.order_by(if asc { expression.asc() } else { expression.desc() })
        }
    }
}

fn playlist_field(help: &str, playlists: &[(String, String)]) -> Field {
    Field::select("playlist", "Playlist", playlists.to_vec()).help(help)
}

/// `getHeaderActions()`: Merge and Unmerge Same ID, Fetch Provider Metadata, Fetch TMDB
/// Metadata, Sync VOD .strm files, Sort by Release Date, and Find & Replace with its undo. The
/// custom channel form and the import and export come later.
async fn header_actions(user: &User, playlists: &[(String, String)]) -> laravel::Result<Vec<Action>> {
    let actions = vec![
        merge::merge_action(
            user,
            format!("{PATH}/merge"),
            Content::Vod,
            "Merge all channels with the same ID into a single channel with failover.",
        )
        .await?,
        merge::unmerge_action(user, format!("{PATH}/unmerge"), Content::Vod).await?,
        Action::post("process_vod", "Fetch Provider Metadata", format!("{PATH}/process-metadata"))
            .icon(Icon::Download)
            .confirm(
                "Fetch Provider Metadata",
                Some("Fetch and process VOD metadata for the selected Source? Only enabled VOD channels will be processed."),
                "Yes, process now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.",
            ))
            .field(playlist_field("Select the Source you would like to fetch VOD metadata for.", playlists))
            .rules_from::<PlaylistForm>(),
        Action::post("fetch_tmdb_ids", "Fetch TMDB Metadata", format!("{PATH}/fetch-tmdb"))
            .icon(Icon::Search)
            .confirm(
                "Fetch TMDB Metadata",
                Some("Search TMDB for matching movies and fetch full metadata (plot, artwork, cast, genres) plus TMDB and IMDB IDs for all VOD channels in the selected source? This also enables Trash Guides compatibility for Radarr."),
                "Yes, fetch metadata now",
            )
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(
                "Overwrite existing TMDB metadata? If disabled, only items missing metadata are fetched.",
            ))
            .field(playlist_field("Select the Source you would like to fetch TMDB IDs for.", playlists))
            .rules_from::<PlaylistForm>(),
        Action::post("sync", "Sync VOD .strm files", format!("{PATH}/sync-strm"))
            .icon(Icon::FileDown)
            .confirm(
                "Sync VOD .strm files",
                Some("Sync selected VOD .strm files now? This will generate .strm files for the selected VOD channels at the path set for the channels."),
                "Yes, sync now",
            )
            .field(playlist_field("Select the Source you would like to fetch VOD metadata for.", playlists))
            .rules_from::<PlaylistForm>(),
        Action::post("sort_release_date", "Sort by Release Date", format!("{PATH}/sort-release-date"))
            .icon(Icon::CalendarDays)
            .confirm(
                "Sort by Release Date",
                Some("Sort all VOD channels in the selected source by release date? This will update the sort order within each group."),
                "Yes, sort now",
            )
            .field(playlist_field(
                "Select the Source you would like to sort VOD channels by release date for.",
                playlists,
            ))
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
        find_replace::header_action(
            user,
            "channels",
            "/channels/find-replace",
            "Select what you would like to find and replace in your channels list.",
            playlists,
            &[
                ("title", "Channel Title"),
                ("name", "Channel Name (tvg-name)"),
                ("info->description", "Description (metadata)"),
                ("info->genre", "Genre (metadata)"),
            ],
        )
        .await?,
        find_replace::header_reset_action(
            "/channels/find-replace-reset",
            "Reset Find & Replace results back to playlist defaults. This will remove any custom values set in the selected column.",
            playlists,
            &[
                ("title", "Channel Title"),
                ("name", "Channel Name (tvg-name)"),
                ("logo", "Channel Logo (tvg-logo)"),
                ("url", "Custom URL (tvg-url)"),
            ],
        ),
        import_export::import_action(format!("{PATH}/import"), playlists),
        import_export::export_action(format!("{PATH}/export"), playlists),
    ];
    Ok(vec![
        Action::visit("create", "Create Custom Channel", format!("{PATH}/create"))
            .icon(Icon::Plus)
            .variant(Variant::Default),
        Action::group("actions", "Actions", actions),
    ])
}

/// "Merge Same ID" over a playlist's VOD (`getMergeAction(contentType: 'vod')`).
pub async fn merge(user: Authenticated<User>, Valid(input): Valid<MergeForm>) -> laravel::Result<Redirect> {
    merge::merge(&user, &input, Content::Vod, None).await?;
    toast(
        "success",
        "Channel merge started",
        Some(&lang::get!(
            "Merging channels in the background. You will be notified once the process is complete."
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn unmerge(user: Authenticated<User>, Valid(input): Valid<UnmergePlaylistForm>) -> laravel::Result<Redirect> {
    merge::unmerge(&user, &input, Content::Vod).await?;
    toast(
        "success",
        "Channel unmerge started",
        Some(&lang::get!(
            "Unmerging channels in the background. You will be notified once the process is complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// What the playlist actions post.
#[laravel::input]
#[validate(anyone)]
pub struct PlaylistForm {
    #[validate(required, label = "Playlist")]
    playlist: Option<String>,
    #[serde(default)]
    overwrite_existing: bool,
    // Sort by Release Date's, required when sent (a request without it sorts newest first)
    #[validate(required, one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: Sometimes<Option<String>>,
}

impl PlaylistForm {
    /// The picked playlist, the user's own.
    async fn playlist(&self, user: &User) -> laravel::Result<Playlist> {
        let id = self.playlist.as_deref().and_then(|id| id.parse::<i64>().ok());
        Playlist::query()
            .filter(Playlist::user_id.eq(user.id))
            .filter(Playlist::id.eq(id.unwrap_or_default()))
            .first()
            .await?
            .or_abort(404)
    }
}

/// "Fetch Provider Metadata" (`ProcessVod`): the playlist's VOD metadata fetched again.
pub async fn process_metadata(
    user: Authenticated<User>,
    Valid(input): Valid<PlaylistForm>,
) -> laravel::Result<Redirect> {
    let playlist = input.playlist(&user).await?;
    ProcessVodMetadata {
        channel_ids: None,
        playlist_id: Some(playlist.id),
        force: input.overwrite_existing,
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Fetching VOD metadata for source",
        Some(&lang::get!(
            "The VOD metadata fetching and processing has been started. You will be notified when it is complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch TMDB Metadata" (`FetchTmdbMetadata`, scope `playlist`): the playlist's enabled VOD looked up.
pub async fn fetch_tmdb(user: Authenticated<User>, Valid(input): Valid<PlaylistForm>) -> laravel::Result<Redirect> {
    if !super::tmdb::has_api_key().await? {
        return Ok(Redirect::back());
    }
    let playlist = input.playlist(&user).await?;
    let count = Channel::query()
        .filter(Channel::playlist_id.eq(playlist.id))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::is_vod.eq(true))
        .filter(Channel::enabled.eq(true))
        .count()
        .await?;
    if count == 0 {
        toast(
            "warning",
            "No VOD channels found",
            Some(&lang::get!("No enabled VOD channels found in the selected source.")),
        )?;
        return Ok(Redirect::back());
    }
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope: crate::media::tmdb::scope::Scope {
                vod_playlist_id: Some(playlist.id),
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
        &format!("Fetching TMDB IDs for {count} VOD channel(s)"),
        Some(&lang::get!(
            "The TMDB metadata fetch has been started. You will be notified when it is complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Sync VOD .strm files" (`SyncVodStrm`): the playlist's files written.
pub async fn sync_strm(user: Authenticated<User>, Valid(input): Valid<PlaylistForm>) -> laravel::Result<Redirect> {
    let playlist = input.playlist(&user).await?;
    RunFollowUps {
        steps: vec![FollowUp::VodStrm(StrmScope {
            playlist_id: Some(playlist.id),
            ..StrmScope::default()
        })],
    }
    .dispatch()
    .await?;
    toast(
        "success",
        ".strm files are being synced for selected VOD channels",
        Some(&lang::get!("You will be notified once complete.")),
    )?;
    Ok(Redirect::back())
}

/// "Sort by Release Date" (`SortVodByReleaseDate`).
pub async fn sort_release_date(
    user: Authenticated<User>,
    Valid(input): Valid<PlaylistForm>,
) -> laravel::Result<Redirect> {
    let playlist = input.playlist(&user).await?;
    let direction = input
        .sort
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "DESC".to_owned());
    crate::playlist::rules::sort_playlist_vod_by_release_date(playlist.id, &direction).await?;
    toast(
        "success",
        "VOD Sorted by Release Date",
        Some(&lang::get!(
            "VOD channels have been sorted by release date across the playlist."
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    update_cells(&channel, input, true).await?;
    Ok(Redirect::back())
}

pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    update_flags(&channel, input, true).await?;
    Ok(Redirect::back())
}

pub async fn logo_type(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<LogoType>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    update_logo_type(&channel, input).await?;
    Ok(Redirect::back())
}
