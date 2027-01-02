//! Live Channels (`ChannelResource`): the user's live channels, one tab per playlist, with their
//! editable cells and switches, the status, EPG, AED and probe filters, and the header's merge,
//! EPG map and Find & Replace actions.

pub(super) mod actions;
pub(in crate::http::handlers::ui) mod form;
pub(super) mod view;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_http::validation::ValidAll;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use super::custom_playlist::CustomScope;
use super::find_replace::{self, FindReplaceForm, Pattern};
use super::import_export;
use super::merge::{self, Content, MergeForm, UnmergePlaylistForm};
use crate::http::handlers::ui::resource::list::{fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Row, Table, TableFilter, TableQuery, TableTab, Tone, Variant, toast,
};
use crate::jobs::SyncPlexDvr;
use crate::media::logos::Logos;
use crate::models::{AedProfile, Channel, Epg, EpgChannel, OutputCustomPlaylist, Playlist, User};
use crate::playlist::find_replace::{Options, Scope};
use crate::playlist::groups::decimal;
use crate::playlist::import::rules::channel_number;
use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format, strings};
use laravel::lang;

const PATH: &str = "/channels";

/// The columns sorted as they are.
const SORTABLE: &[&str] = &[
    "sort",
    "enabled",
    "can_merge",
    "last_scrubber_live",
    "last_scrubbed_at",
    "shift",
    "group",
    "probe_enabled",
    "stream_stats_probed_at",
    "epg_map_enabled",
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
    "channel",
    "failovers_count",
    "epg_channel",
    "aed_profile",
    "playlist",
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
#[page("channels/Index")]
pub struct Index {
    subheading: String,
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ChannelQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    status: Option<String>,
    epg: Option<String>,
    aed: Option<String>,
    probe: Option<String>,
    /// A custom playlist's Custom Group filter.
    custom_group: Option<String>,
}

impl ChannelQuery {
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

/// The live channels.
pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<ChannelQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let root_url = crate::http::base_url::root_url(&request);
    let table = table(&user, &query, &root_url).await?;
    Ok(Index {
        subheading: lang::get!("NOTE: Playlist channel output order is based on: 1 Sort order, 2 Channel no. and 3 Channel title - in that order. You can edit your Playlist output to auto sort as well, which will define the sort order based on the playlist order."),
        table,
    }
    .render())
}

/// The user's live channels (`getTableQuery()`), without AIOStreams failover clones.
fn owned(user: &User) -> db::Builder<Channel> {
    Channel::query()
        .filter(Channel::user_id.eq(user.id))
        .filter(Channel::is_vod.eq(false))
        .filter(Channel::is_aio_failover_clone.eq(false))
}

/// The user's playlists, by name.
async fn playlists(user: &User) -> laravel::Result<Vec<Playlist>> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await
}

/// `ChannelNumber::format()`: a whole number, or `major.minor` for a sub-channel.
pub(super) fn channel_number_label(channel: &Channel) -> Option<String> {
    let major = channel.channel?;
    Some(match channel.channel_minor.filter(|minor| *minor > 0) {
        Some(minor) => format!("{major}.{minor}"),
        None => major.to_string(),
    })
}

/// `infoDescription()`: the provider's description or plot, when there's one.
fn info_description(channel: &Channel) -> Option<String> {
    let info = channel.info.as_ref()?.as_object()?;
    let description = info
        .get("description")
        .filter(|value| !value.is_null())
        .or_else(|| info.get("plot").filter(|value| !value.is_null()))
        .map(crate::support::json::to_string)
        .unwrap_or_default();
    let description = strings::trim(&description);
    (!description.is_empty()).then(|| limit(description, 200))
}

/// `Str::limit($value, $limit)`: cut to fit, ending in "...".
pub(in crate::http::handlers::ui) fn limit(value: &str, limit: usize) -> String {
    let cut = strings::str_limit(value, limit);
    if cut == value { cut } else { format!("{cut}...") }
}

/// `->limit(40)`, for the relationship name columns.
pub(super) fn limited(value: Option<&String>) -> Option<String> {
    value.map(|value| limit(value, 40))
}

/// `empty($record->stream_stats)`: no stats, or an empty list or object.
pub(super) fn stats_empty(stats: &Option<Value>) -> bool {
    match stats {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(items)) => items.is_empty(),
        Some(_) => false,
    }
}

/// `ListChannels::setupTabs($groupId)` (and `ListVod`'s, with its DVR tab): a group's channels
/// by status, with the picked tab.
pub(super) async fn status_tabs(
    base: impl Fn() -> db::Builder<Channel>,
    vod: bool,
    active: Option<&str>,
) -> laravel::Result<(Vec<TableTab>, String)> {
    let all = if vod { "All VOD Channels" } else { "All Live Channels" };
    let mut names = vec![
        ("all", all),
        ("enabled", "Enabled"),
        ("disabled", "Disabled"),
        ("failover", "Failover"),
        ("custom", "Custom"),
    ];
    if vod {
        names.push(("dvr", "DVR"));
    }
    let mut tabs = Vec::with_capacity(names.len());
    for (name, label) in names {
        let count = status_filtered(base(), name).count().await? as i64;
        tabs.push(TableTab::new(name, &lang::get!(label), None, Some(count)));
    }
    let active = active
        .filter(|tab| tabs.iter().any(|offered| offered.name == *tab))
        .unwrap_or("all")
        .to_owned();
    Ok((tabs, active))
}

/// A status tab's channels.
pub(super) fn status_filtered(records: db::Builder<Channel>, tab: &str) -> db::Builder<Channel> {
    match tab {
        "enabled" => records.filter(Channel::enabled.eq(true)),
        "disabled" => records.filter(Channel::enabled.eq(false)),
        "failover" => records.has(Channel::failovers),
        "custom" => records.filter(Channel::is_custom.eq(true)),
        "dvr" => records.filter(Channel::dvr_recording_id.is_not_null()),
        _ => records,
    }
}

/// Which channels a table lists.
enum Listed<'a> {
    /// The user's, one tab per playlist.
    All,
    /// A group's, by status.
    Group(i64),
    /// A custom playlist's.
    Custom(&'a CustomScope),
}

/// The channels a table lists (a group's, a custom playlist's, else a playlist tab's), narrowed
/// by its tab, filters and search, in its default order: the page's rows before paging, and the
/// rows a bulk action on Select all takes (`selection_ids`).
pub(in crate::http::handlers::ui::content) fn matching(
    user: &User,
    query: &ChannelQuery,
    group: Option<i64>,
    custom: Option<&CustomScope>,
    active_tab: &str,
) -> db::Builder<Channel> {
    let mut records = match custom {
        Some(scope) => scope.filtered(scope.ordered(scope.members(owned(user))), query.custom_group.as_deref()),
        None => owned(user).order_by(Channel::sort.asc()),
    };
    if let Some(group_id) = group {
        records = status_filtered(records.filter(Channel::group_id.eq(group_id)), active_tab);
    } else if let Some(playlist_id) = active_tab
        .strip_prefix("playlist_")
        .and_then(|id| id.parse::<i64>().ok())
    {
        records = records.filter(Channel::playlist_id.eq(playlist_id));
    }
    records = filtered(records, query);
    if let Some(search) = query.table().search() {
        let mut terms: Vec<db::Condition> = SEARCHABLE.iter().map(|column| col(*column).contains(search)).collect();
        // The EPG channel's, its EPG's and the AED profile's names (`orWhereHas`)
        let epgs = Epg::query().filter(col("name").contains(search)).select_column(Epg::id);
        terms.push(
            Channel::epg_channel_id.is_in(
                EpgChannel::query()
                    .filter(col("name").contains(search))
                    .select_column(EpgChannel::id),
            ),
        );
        terms.push(
            Channel::epg_channel_id.is_in(
                EpgChannel::query()
                    .filter(EpgChannel::epg_id.is_in(epgs))
                    .select_column(EpgChannel::id),
            ),
        );
        terms.push(
            Channel::aed_profile_id.is_in(
                AedProfile::query()
                    .filter(col("name").contains(search))
                    .select_column(AedProfile::id),
            ),
        );
        if let Some(scope) = custom {
            terms.push(scope.searched(search));
        }
        records = records.filter(db::any(terms));
    }
    records
}

/// The table (`setupTable()`), on its playlist's tab (`getTabs()`).
async fn table(user: &User, query: &ChannelQuery, root_url: &str) -> laravel::Result<Table> {
    table_in(user, query, root_url, Listed::All).await
}

/// A custom playlist's live channels (`ChannelsRelationManager`), with the group and playlist
/// columns, the pivot's cells and the relation's actions.
pub(in crate::http::handlers::ui) async fn custom_playlist_table(
    user: &User,
    scope: &CustomScope,
    query: &ChannelQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, Listed::Custom(scope)).await
}

/// A group's channels (`ChannelsRelationManager`): the status tabs instead of the playlists',
/// without the group and playlist columns or the page's header actions.
pub(in crate::http::handlers::ui::content) async fn group_table(
    user: &User,
    group_id: i64,
    query: &ChannelQuery,
    root_url: &str,
) -> laravel::Result<Table> {
    table_in(user, query, root_url, Listed::Group(group_id)).await
}

async fn table_in(user: &User, query: &ChannelQuery, root_url: &str, listed: Listed<'_>) -> laravel::Result<Table> {
    let playlists = playlists(user).await?;
    let group = match listed {
        Listed::Group(group_id) => Some(group_id),
        _ => None,
    };
    let custom = match listed {
        Listed::Custom(scope) => Some(scope),
        _ => None,
    };
    let (tabs, active_tab) = match (group, custom) {
        // The custom playlist's tabs are the edit page's relations
        (_, Some(_)) => (Vec::new(), String::new()),
        (Some(group_id), _) => {
            status_tabs(
                || owned(user).filter(Channel::group_id.eq(group_id)),
                false,
                query.active_tab.as_deref(),
            )
            .await?
        }
        (None, None) => {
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
    let mut records = matching(user, query, group, custom, &active_tab)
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

    // The page's EPG channels, their EPGs, AED profiles and custom playlists
    let epg_channels: HashMap<i64, EpgChannel> = EpgChannel::query()
        .filter(EpgChannel::id.is_in(records.iter().filter_map(|channel| channel.epg_channel_id)))
        .get()
        .await?
        .into_iter()
        .map(|epg_channel| (epg_channel.id, epg_channel))
        .collect();
    let epgs: HashMap<i64, String> = Epg::query()
        .filter(Epg::id.is_in(epg_channels.values().map(|epg_channel| epg_channel.epg_id)))
        .get()
        .await?
        .into_iter()
        .map(|epg| (epg.id, epg.name))
        .collect();
    let aed_profiles: HashMap<i64, String> = AedProfile::query()
        .filter(AedProfile::id.is_in(records.iter().filter_map(|channel| channel.aed_profile_id)))
        .get()
        .await?
        .into_iter()
        .map(|profile| (profile.id, profile.name))
        .collect();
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

    let mut rows = Vec::with_capacity(records.len());
    for channel in &records {
        let playlist = channel.playlist.as_ref();
        let custom_playlist = channel.custom_playlist_id.and_then(|id| custom_playlists.get(&id));
        let epg_channel = channel.epg_channel_id.and_then(|id| epg_channels.get(&id));
        let title = channel
            .title_custom
            .clone()
            .filter(|title| !title.is_empty())
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let auto_sorted = !channel.is_custom.unwrap_or(false) && playlist.is_some_and(|playlist| playlist.auto_sort);

        let mut row = Row::new(channel.id.to_string())
            .cell("logo", logos.channel_logo_url(channel).await?)
            .cell("info", title)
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
            .cell("last_scrubbed_at", formatted(channel.last_scrubbed_at))
            .tooltip(
                "last_scrubbed_at",
                match channel.last_scrubbed_at {
                    Some(at) => format!("{} {}", lang::get!("Scrubbed"), since(at, now, &timezone)),
                    None => lang::get!("Never scrubbed"),
                },
            )
            .cell("failovers_count", channel.failovers.count() as i64)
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
            .cell("probe_enabled", channel.probe_enabled)
            .cell("epg_map_enabled", channel.epg_map_enabled)
            .cell("epg_channel", limited(epg_channel.map(|epg_channel| &epg_channel.name)))
            .cell(
                "epg_source",
                limited(epg_channel.and_then(|epg_channel| epgs.get(&epg_channel.epg_id))),
            )
            .cell(
                "aed_profile",
                limited(channel.aed_profile_id.and_then(|id| aed_profiles.get(&id))),
            )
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
            .cell("created_at", formatted(channel.created_at))
            .cell("updated_at", formatted(channel.updated_at))
            .actions(if channel.is_custom.unwrap_or(false) {
                &["play", "view", "edit", "delete"]
            } else {
                &["play", "view", "edit"]
            });
        if let Some(description) = info_description(channel) {
            row = row.description("info", description);
        }
        if let Some(scope) = custom {
            row = scope.row(
                row,
                memberships.get(&channel.id),
                channel.sort.as_ref().map(|sort| decimal(sort).to_string()),
                channel_number_label(channel),
            );
        }

        // The scrubber's last result (`resolveScrubberStatus()`)
        let ago = channel.last_scrubbed_at.map(|at| since(at, now, &timezone));
        let (scrubber, scrubber_tooltip) = match channel.last_scrubber_live {
            Some(true) => ("live", Some(lang::get!("Last scrubber result: live"))),
            Some(false) => ("dead", Some(lang::get!("Last scrubber result: dead"))),
            None => ("unknown", None),
        };
        let scrubber_tooltip = match (scrubber_tooltip, ago) {
            (Some(result), Some(ago)) => format!("{result} ({ago})"),
            (Some(result), None) => result,
            (None, _) => lang::get!("No scrubber result recorded yet"),
        };
        row = row
            .cell("last_scrubber_live", scrubber)
            .tooltip("last_scrubber_live", scrubber_tooltip);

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
        columns: match custom {
            Some(scope) => scope.columns(columns(proxy_column)),
            None => scoped_columns(columns(proxy_column), group.is_some()),
        },
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: match (group, custom) {
            (_, Some(scope)) => scope.header_actions(),
            (Some(_), None) => Vec::new(),
            (None, None) => header_actions(user, &playlist_choices).await?,
        },
        row_actions: custom
            .map(|scope| scope.detach_action())
            .into_iter()
            .chain([
                Action::play("play", "Play Channel", "/player/items/channel/{key}"),
                Action::visit("view", "View", format!("{PATH}/{{key}}"))
                    .icon(Icon::Eye)
                    .icon_only()
                    .slide_over(),
                Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
                    .icon(Icon::Pencil)
                    .icon_only()
                    .slide_over(),
                Action::delete("delete", "Delete", format!("{PATH}/{{key}}"))
                    .icon_only()
                    .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            ])
            .collect(),
        bulk_actions: match custom {
            Some(scope) => scope.bulk_actions(actions::bulk_actions(user).await?).await?,
            None => actions::bulk_actions(user).await?,
        },
        empty: "No channels".to_owned(),
        record_action: None,
        poll: None,
        select_all: Some(super::selection::Scope::live(group, custom)),
        filters,
    })
}

/// `getTableColumns()`.
/// A group's table leaves out the group and playlist columns (`showGroup`, `showPlaylist`).
pub(super) fn scoped_columns(columns: Vec<Column>, scoped: bool) -> Vec<Column> {
    if !scoped {
        return columns;
    }
    columns
        .into_iter()
        .filter(|column| column.name != "group" && column.name != "playlist")
        .collect()
}

fn columns(proxy_column: bool) -> Vec<Column> {
    let cells = format!("{PATH}/{{key}}/cells");
    let flags = format!("{PATH}/{{key}}/flags");
    let mut columns = vec![
        Column::image("logo", "Logo").toggleable(),
        Column::text("info", "Info").sortable().toggleable(),
        Column::text_input("sort", "Sort Order", &cells).sortable().toggleable(),
        Column::toggle("enabled", "Enabled", &flags).sortable().toggleable(),
        Column::toggle("can_merge", "Merge Enabled", &flags).sortable().hidden(),
        Column::icon(
            "last_scrubber_live",
            "Scrubber",
            &[
                ("live", Icon::CircleCheck, Tone::Success),
                ("dead", Icon::CircleX, Tone::Danger),
                ("unknown", Icon::CircleHelp, Tone::Gray),
            ],
        )
        .sortable()
        .toggleable(),
        Column::text("last_scrubbed_at", "Last Scrubbed")
            .sortable()
            .toggleable(),
        Column::badge("failovers_count", "Failovers").sortable().toggleable(),
        Column::text_input("stream_id_custom", "ID", &cells).sortable().hidden(),
        Column::text_input("title_custom", "Title", &cells).sortable().hidden(),
        Column::text_input("name_custom", "Name", &cells)
            .sortable()
            .toggleable(),
        Column::text_input("channel", "Channel", &cells).sortable().toggleable(),
        Column::text_input("url_custom", "URL", &cells).hidden(),
        Column::text_input("shift", "Time Shift", &cells).sortable().hidden(),
        Column::badge("group", "Group").sortable().toggleable(),
        Column::toggle("probe_enabled", "Probe Enabled", &flags)
            .sortable()
            .hidden(),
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
        Column::toggle("epg_map_enabled", "Mapping Enabled", &flags)
            .sortable()
            .hidden(),
        Column::text("epg_channel", "EPG Channel").sortable().toggleable(),
        Column::text("epg_source", "EPG Source").toggleable(),
        Column::text("aed_profile", "AED Profile").sortable().toggleable(),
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
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]);
    columns
}

/// The status tabs (`status-tabs`) and `getTableFilters()`'s toggles, as selects.
fn filters(query: &ChannelQuery) -> Vec<TableFilter> {
    vec![
        TableFilter::new(
            "status",
            "Status",
            vec![
                Choice::new("enabled", "Enabled"),
                Choice::new("disabled", "Disabled"),
                Choice::new("failover", "Failover"),
                Choice::new("custom", "Custom"),
            ],
            query.status.clone(),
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
            "aed",
            "AED Profile",
            vec![
                Choice::new("applied", "AED Profile applied"),
                Choice::new("not_applied", "AED Profile not applied"),
            ],
            query.aed.clone(),
        ),
        TableFilter::new(
            "probe",
            "Probe",
            vec![
                Choice::new("probed", "Probed"),
                Choice::new("probe_failed", "Probe failed"),
                Choice::new("not_probed", "Not probed"),
            ],
            query.probe.clone(),
        ),
    ]
}

/// The filters' queries (`modifyQueryWithActiveTab()` and the filters' `query()`).
fn filtered(mut records: db::Builder<Channel>, query: &ChannelQuery) -> db::Builder<Channel> {
    match query.status.as_deref() {
        Some("enabled") => records = records.filter(Channel::enabled.eq(true)),
        Some("disabled") => records = records.filter(Channel::enabled.eq(false)),
        Some("failover") => records = records.has(Channel::failovers),
        Some("custom") => records = records.filter(Channel::is_custom.eq(true)),
        _ => {}
    }
    match query.epg.as_deref() {
        Some("mapped") => records = records.filter(Channel::epg_channel_id.is_not_null()),
        Some("un_mapped") => records = records.filter(Channel::epg_channel_id.is_null()),
        _ => {}
    }
    match query.aed.as_deref() {
        Some("applied") => records = records.filter(Channel::aed_profile_id.is_not_null()),
        Some("not_applied") => records = records.filter(Channel::aed_profile_id.is_null()),
        _ => {}
    }
    // A JSON column compares as text to tell an empty list from stats
    match query.probe.as_deref() {
        Some("probed") => {
            records = records
                .filter(Channel::stream_stats_probed_at.is_not_null())
                .filter(Channel::stream_stats.is_not_null())
                .filter(db::raw!("CAST(stream_stats AS TEXT) != '[]'"))
                .filter(Channel::probe_enabled.eq(true));
        }
        Some("probe_failed") => {
            records = records
                .filter(Channel::stream_stats_probed_at.is_not_null())
                .filter(db::any([
                    Channel::stream_stats.is_null(),
                    db::raw!("CAST(stream_stats AS TEXT) = '[]'").into(),
                ]))
                .filter(Channel::probe_enabled.eq(true));
        }
        Some("not_probed") => {
            records = records
                .filter(Channel::stream_stats_probed_at.is_null())
                .filter(Channel::probe_enabled.eq(true));
        }
        _ => {}
    }
    records
}

/// The columns' `sortable(query: ...)`, and the relationships' names. Raw, as the builder orders
/// by columns, and these are expressions (or another table's column).
fn sorted(records: db::Builder<Channel>, column: &str, direction: resource::Direction) -> db::Builder<Channel> {
    let asc = direction == resource::Direction::Asc;
    macro_rules! by {
        ($expression:literal) => {
            records.order_by(if asc {
                db::raw!($expression).asc()
            } else {
                db::raw!($expression).desc()
            })
        };
    }
    match column {
        "info" | "title_custom" => by!("COALESCE(title_custom, title)"),
        "stream_id_custom" => by!("COALESCE(stream_id_custom, stream_id)"),
        "name_custom" => by!("COALESCE(name_custom, name)"),
        "channel" => {
            if asc {
                records
                    .order_by(Channel::channel.asc())
                    .order_by(db::raw!("COALESCE(channels.channel_minor, 0)").asc())
            } else {
                records
                    .order_by(Channel::channel.desc())
                    .order_by(db::raw!("COALESCE(channels.channel_minor, 0)").desc())
            }
        }
        "failovers_count" => records.order_by(if asc {
            Channel::failovers.count().asc()
        } else {
            Channel::failovers.count().desc()
        }),
        "epg_channel" => {
            by!("(SELECT epg_channels.name FROM epg_channels WHERE epg_channels.id = channels.epg_channel_id)")
        }
        "aed_profile" => {
            by!("(SELECT aed_profiles.name FROM aed_profiles WHERE aed_profiles.id = channels.aed_profile_id)")
        }
        _ => by!("(SELECT playlists.name FROM playlists WHERE playlists.id = channels.playlist_id)"),
    }
}

/// `getHeaderActions()`: Merge and Unmerge Same ID, the EPG map and its undo, and Find & Replace
/// with its undo, and the import and export, beside Create Custom Channel.
async fn header_actions(user: &User, playlists: &[(String, String)]) -> laravel::Result<Vec<Action>> {
    let mut actions = vec![
        merge::merge_action(
            user,
            format!("{PATH}/merge"),
            Content::Live,
            "Merge all channels with the same ID into a single channel with failover.",
        )
        .await?,
        merge::unmerge_action(user, format!("{PATH}/unmerge"), Content::Live).await?,
    ];
    actions.extend(crate::http::handlers::ui::epg::maps::map_actions(user).await?);
    actions.push(
        find_replace::header_action(
            user,
            "channels",
            &format!("{PATH}/find-replace"),
            "Select what you would like to find and replace in your channels list.",
            playlists,
            &[
                ("title", "Channel Title"),
                ("name", "Channel Name (tvg-name)"),
                ("logo", "Channel Logo (tvg-logo)"),
                ("url", "Custom URL (tvg-url)"),
            ],
        )
        .await?,
    );
    actions.push(find_replace::header_reset_action(
        &format!("{PATH}/find-replace-reset"),
        "Reset Find & Replace results back to playlist defaults. This will remove any custom values set in the selected column.",
        playlists,
        &[
            ("title", "Channel Title"),
            ("name", "Channel Name (tvg-name)"),
            ("logo", "Channel Logo (tvg-logo)"),
            ("url", "Custom URL (tvg-url)"),
        ],
    ));
    actions.push(import_export::import_action(format!("{PATH}/import"), playlists));
    actions.push(import_export::export_action(format!("{PATH}/export"), playlists));
    Ok(vec![
        Action::visit("create", "Create Custom Channel", format!("{PATH}/create"))
            .icon(Icon::Plus)
            .variant(Variant::Default),
        Action::group("actions", "Actions", actions),
    ])
}

/// The user's live channel.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Channel> {
    owned(user).filter(Channel::id.eq(id)).first().await?.or_abort(404)
}

async fn save(channel: &Channel, values: db::Values) -> laravel::Result<()> {
    Channel::query()
        .filter(Channel::id.eq(channel.id))
        .update_values(values.set("updated_at", fresh_timestamp().await?))
        .await?;
    Ok(())
}

/// "Merge Same ID" over a playlist's channels (`PlaylistService::getMergeAction()`).
pub async fn merge(user: Authenticated<User>, Valid(input): Valid<MergeForm>) -> laravel::Result<Redirect> {
    merge::merge(&user, &input, Content::Live, None).await?;
    toast(
        "success",
        "Channel merge started",
        Some(&lang::get!(
            "Merging channels in the background. You will be notified once the process is complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// "Unmerge Same ID" over a playlist's channels, or every one (`getUnmergeAction()`).
pub async fn unmerge(user: Authenticated<User>, Valid(input): Valid<UnmergePlaylistForm>) -> laravel::Result<Redirect> {
    merge::unmerge(&user, &input, Content::Live).await?;
    toast(
        "success",
        "Channel unmerge started",
        Some(&lang::get!(
            "Unmerging channels in the background. You will be notified once the process is complete."
        )),
    )?;
    Ok(Redirect::back())
}

/// The text cells (`TextInputColumn`s); an emptied one saves null.
#[laravel::input]
#[validate(anyone)]
pub struct Cells {
    sort: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "ID")]
    stream_id_custom: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Title")]
    title_custom: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Name")]
    name_custom: Sometimes<Option<String>>,
    channel: Sometimes<Option<String>>,
    #[validate(url, label = "URL")]
    url_custom: Sometimes<Option<String>>,
    shift: Sometimes<Option<String>>,
    tvg_shift: Sometimes<Option<String>>,
}

/// `numeric` (and `min:0` when `at_least_zero`): the value as a number, else the message.
pub(in crate::http::handlers::ui) fn numeric(value: &str, label: &str, at_least_zero: bool) -> Result<f64, String> {
    let attribute = lang::get!(label);
    let number = value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .ok_or_else(|| lang::get!("The :attribute field must be a number.", attribute = attribute))?;
    if at_least_zero && number < 0.0 {
        return Err(lang::get!(
            "The :attribute field must be at least :min.",
            attribute = attribute,
            min = 0
        ));
    }
    Ok(number)
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    update_cells(&channel, input, false).await?;
    Ok(Redirect::back())
}

/// The editable cells' save, which a VOD's channel number (a whole number, `integer|min:0`)
/// differs in.
pub(super) async fn update_cells(channel: &Channel, input: Cells, vod: bool) -> laravel::Result<()> {
    let blank = |value: Option<String>| value.filter(|value| !value.is_empty());
    let mut values = db::Values::new();
    let mut dirty = false;
    if let Sometimes::Present(sort) = input.sort {
        let sort = match blank(sort).map(|sort| numeric(&sort, "Sort Order", true)) {
            None => None,
            Some(Ok(sort)) => Some(sort),
            Some(Err(message)) => laravel::validation::invalid!(sort => message),
        };
        if sort != channel.sort.as_ref().map(decimal) {
            values = values.set("sort", sort);
            dirty = true;
        }
    }
    for (column, value, current) in [
        ("stream_id_custom", input.stream_id_custom, &channel.stream_id_custom),
        ("title_custom", input.title_custom, &channel.title_custom),
        ("name_custom", input.name_custom, &channel.name_custom),
        ("url_custom", input.url_custom, &channel.url_custom),
    ] {
        if let Sometimes::Present(value) = value {
            let value = blank(value);
            if &value != current {
                values = values.set(column, value);
                dirty = true;
            }
        }
    }
    if vod && let Sometimes::Present(number) = input.channel {
        let number = match blank(number) {
            None => None,
            Some(number) => match number.trim().parse::<i64>() {
                Ok(number) if number >= 0 => Some(number),
                Ok(_) => {
                    laravel::validation::invalid!(channel => lang::get!("The :attribute field must be at least :min.", attribute = "channel", min = 0))
                }
                Err(_) => {
                    laravel::validation::invalid!(channel => lang::get!("The :attribute field must be an integer.", attribute = "channel"))
                }
            },
        };
        if number != channel.channel.map(i64::from) {
            values = values.set("channel", number);
            dirty = true;
        }
    } else if let Sometimes::Present(number) = input.channel {
        // `ChannelNumber::PATTERN`, then `ChannelNumber::toAttributes()`
        let number = blank(number);
        if let Some(number) = number.as_deref()
            && !valid_channel_number(number)
        {
            laravel::validation::invalid!(channel => lang::get!("Use a whole number, or a sub-channel like 5.1."));
        }
        let (major, minor) = channel_number(number.map(Value::String).as_ref());
        let current = (channel.channel.map(i64::from), channel.channel_minor.map(i64::from));
        if (major, minor) != current {
            values = values.set("channel", major).set("channel_minor", minor);
            dirty = true;
        }
    }
    if let Sometimes::Present(shift) = input.shift {
        let shift = match blank(shift).map(|shift| numeric(&shift, "Time Shift", true)) {
            None => None,
            Some(Ok(shift)) => Some(shift as i64),
            Some(Err(message)) => laravel::validation::invalid!(shift => message),
        };
        if shift != channel.shift.map(i64::from) {
            values = values.set("shift", shift);
            dirty = true;
        }
    }
    if let Sometimes::Present(shift) = input.tvg_shift {
        let shift = blank(shift);
        if let Some(Err(message)) = shift.as_deref().map(|shift| numeric(shift, "EPG Shift", false)) {
            laravel::validation::invalid!(tvg_shift => message);
        }
        if shift != channel.tvg_shift {
            values = values.set("tvg_shift", shift);
            dirty = true;
        }
    }
    // Saved only when something changed (`Model::save()` on a clean model)
    if dirty {
        save(channel, values).await?;
    }
    Ok(())
}

/// `ChannelNumber::PATTERN`: `^\d{1,9}(\.\d{1,4})?$`.
pub(in crate::http::handlers::ui) fn valid_channel_number(value: &str) -> bool {
    let digits =
        |part: &str, max: usize| (1..=max).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit());
    match value.split_once('.') {
        Some((major, minor)) => digits(major, 9) && digits(minor, 4),
        None => digits(value, 9),
    }
}

/// The switches (`ToggleColumn`s).
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
    can_merge: Option<bool>,
    probe_enabled: Option<bool>,
    epg_map_enabled: Option<bool>,
}

pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    update_flags(&channel, input, false).await?;
    Ok(Redirect::back())
}

/// The switches' save. A VOD's toggle doesn't resync the Plex DVR lineup, and an AIOStreams
/// VOD's merge and probe switches are locked.
pub(super) async fn update_flags(channel: &Channel, input: Flags, vod: bool) -> laravel::Result<()> {
    let locked = vod && channel.aio_integration_id.is_some();
    let mut values = db::Values::new();
    let mut dirty = false;
    let manual_merge = !vod && input.can_merge.is_some();
    for (column, value, current) in [
        ("enabled", input.enabled, channel.enabled.unwrap_or(false)),
        ("can_merge", input.can_merge, channel.can_merge.unwrap_or(false)),
        ("probe_enabled", input.probe_enabled, channel.probe_enabled),
        ("epg_map_enabled", input.epg_map_enabled, channel.epg_map_enabled),
    ] {
        if locked && matches!(column, "can_merge" | "probe_enabled") {
            continue;
        }
        if let Some(value) = value.filter(|value| *value != current || (manual_merge && column == "can_merge")) {
            values = values.set(column, value);
            dirty = true;
        }
    }
    if manual_merge {
        let values = values.set("updated_at", fresh_timestamp().await?);
        crate::playlist::channels::manual_merge(&[channel.id], values, None).await?;
    } else if dirty {
        save(channel, values).await?;
    }
    if !vod && input.enabled.is_some() {
        // `afterStateUpdated()`: the Plex DVR lineup follows the enabled channels
        SyncPlexDvr::queue_if_configured(None, "channel_toggle").await?;
    }
    Ok(())
}

/// The Preferred Icon select (`SelectColumn`).
#[laravel::input]
#[validate(anyone)]
pub struct LogoType {
    #[validate(required, one_of(["channel", "epg"]), label = "Preferred Icon")]
    logo_type: Option<String>,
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

pub(super) async fn update_logo_type(channel: &Channel, input: LogoType) -> laravel::Result<()> {
    if input.logo_type != channel.logo_type {
        save(channel, db::Values::new().set("logo_type", input.logo_type)).await?;
    }
    Ok(())
}

/// "Find & Replace" on channels: the selected channels, or a playlist's (or every) channel.
async fn run_find_replace(
    user: &User,
    input: &FindReplaceForm,
    pattern: Option<&Pattern>,
) -> laravel::Result<Redirect> {
    let reset = pattern.is_none();
    let (use_regex, find, replace_with) = Pattern::parts(pattern);
    let mut scope = Scope {
        user_id: Some(user.id),
        ..Scope::default()
    };
    if input.keys.is_empty() && input.selection.is_none() {
        scope.playlist_id = input.playlist_id(user).await?;
    } else {
        scope.ids = Some(actions::ids(user, &input.keys, input.selection.as_ref()).await?);
    }
    let job = if reset {
        "ChannelFindAndReplaceReset"
    } else {
        "ChannelFindAndReplace"
    };
    find_replace::queue(
        user,
        job,
        Options {
            target: "channels".to_owned(),
            reset,
            column: Some(input.column().unwrap_or_else(|| "title".to_owned())),
            use_regex,
            find_replace: find,
            replace_with,
            scope,
        },
    )
    .await?;
    if reset {
        find_replace::reset_started()?;
    } else {
        find_replace::started()?;
    }
    Ok(Redirect::back())
}

pub async fn find_replace(
    user: Authenticated<User>,
    ValidAll((input, pattern), _): ValidAll<(FindReplaceForm, Pattern)>,
) -> laravel::Result<Redirect> {
    run_find_replace(&user, &input, Some(&pattern)).await
}

pub async fn find_replace_reset(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    run_find_replace(&user, &input, None).await
}

#[cfg(test)]
mod tests {
    use super::valid_channel_number;

    #[test]
    fn checks_channel_numbers_like_the_pattern() {
        for valid in ["7", "5.1", "123456789", "5.1234"] {
            assert!(valid_channel_number(valid), "{valid}");
        }
        for invalid in ["", "5.", ".1", "5.12345", "1234567890", "-1", "5.1.2", "a"] {
            assert!(!valid_channel_number(invalid), "{invalid}");
        }
    }
}
