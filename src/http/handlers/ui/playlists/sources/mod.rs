//! Sources (`App\Filament\Resources\Playlists\PlaylistResource`): the user's provider
//! playlists, with their counts and sync progress, and the actions that sync, reset, fetch
//! metadata for, duplicate, purge and delete them, and their Proxy and Auto Sync switches.
//! Its create and edit form is `form`'s, whose tabs are the modules beside it, and Migrate
//! Provider is `migrate_provider`'s.

pub(in crate::http::handlers::ui) mod dynamic_groups;
pub(super) mod form;
pub(super) mod migrate_provider;
pub(crate) mod output;
pub(super) mod processing;
pub(super) mod syncs;

use laravel::auth::Authenticated;
use laravel::cache;
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ZonedDateTime};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp, status_label, sync_time};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Stat, Table, TableQuery, Tone, Variant, toast,
};
use crate::jobs::RunFollowUps;
use crate::media::source_match;
use crate::media::tmdb::scope::Scope;
use crate::models::{MediaServerIntegration, Playlist, User};
use crate::playlist::actions;
use crate::playlist::follow_ups::{FollowUp, TmdbLookup};
use crate::playlist::output::{self as playlist_output, Kind};
use crate::proxy::playlist::Pool;
use crate::proxy::profiles::{self, PlaylistProfile};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_date_format};

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "url"];

/// The columns that sort by their own value.
const SORTABLE: &[&str] = &[
    "id",
    "name",
    "available_streams",
    "status",
    "progress",
    "vod_progress",
    "series_progress",
    "enable_proxy",
    "auto_sync",
    "synced",
    "sync_interval",
    "sync_time",
    "created_at",
    "updated_at",
];

/// The count columns, which sort by their relationship's count.
const COUNTED: &[&str] = &[
    "groups_count",
    "live_channels_count",
    "vod_channels_count",
    "series_count",
];

/// `Playlist::isMediaServerPlaylist()`.
const MEDIA_SERVER_SOURCES: [&str; 5] = ["emby", "jellyfin", "plex", "local_media", "aiostreams"];

/// The sources.
#[derive(Page)]
#[page("sources/Index")]
pub struct Index {
    table: Table,
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());

    let mut records = Playlist::query().filter(Playlist::user_id.eq(user.id)).with_count((
        Playlist::groups,
        Playlist::series,
        Playlist::enabled_series,
        Playlist::live_channels,
        Playlist::enabled_live_channels,
        Playlist::vod_channels,
        Playlist::enabled_vod_channels,
    ));
    // A count column sorts by its relationship's count, which `paginate` can't name
    let sorted = [SORTABLE, COUNTED].concat();
    let sort = query.sort(&sorted);
    let mut page_query = query.clone();
    if let Some(sort) = sort.as_ref().filter(|sort| COUNTED.contains(&sort.column.as_str())) {
        let count = match sort.column.as_str() {
            "groups_count" => Playlist::groups.count(),
            "live_channels_count" => Playlist::live_channels.count(),
            "vod_channels_count" => Playlist::vod_channels.count(),
            _ => Playlist::series.count(),
        };
        records = records.order_by(match sort.direction {
            resource::Direction::Asc => count.asc(),
            resource::Direction::Desc => count.desc(),
        });
        page_query.sort = None;
    }
    let (playlists, _, pagination) = resource::paginate(records, &page_query, SEARCHABLE, SORTABLE, "id").await?;

    let format_zoned = |at: &ZonedDateTime| php_date_format::format(at, &date_format);
    let formatted = |at: Option<Timestamp>| {
        // The columns hold the editor's wall clock, which reads back as UTC
        at.map(|at| format_zoned(&at.to_zoned_datetime(TimeZone::UTC)))
    };
    let mut syncing = false;
    let mut rows = Vec::with_capacity(playlists.len());
    for playlist in &playlists {
        let processing = is_processing(playlist);
        syncing |= processing || playlist.status == "processing";
        rows.push(row(playlist, processing, &formatted, &format_zoned, &timezone).await?);
    }

    let sports = crate::sports::Sports::new(&settings, app_time::instant(), timezone.clone()).is_enabled();
    // Copy Changes' targets: the user's playlists (the source itself is refused)
    let targets: Vec<(String, String)> = Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    let mut row_actions = vec![
        playlist_actions(targets),
        Action::visit("edit", "Edit", "/playlists/{key}/edit")
            .icon(Icon::Pencil)
            .icon_only(),
        Action::visit("manage", "Manage", "/easy-editor?playlistId={key}")
            .icon(Icon::Sparkles)
            .icon_only(),
    ];
    if sports {
        row_actions.push(
            Action::visit("sports", "Sports", "/sports-games?playlistId={key}")
                .icon(Icon::Trophy)
                .icon_only(),
        );
    }
    row_actions.push(
        Action::visit("view", "View", "/playlists/{key}")
            .icon(Icon::Eye)
            .icon_only(),
    );

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: columns(can_use_proxy(&user)),
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New source", "/playlists/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions,
        bulk_actions: vec![
            Action::post("process", "Process selected", "/playlists/process")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Process selected",
                    Some("Process the selected source(s) now?"),
                    "Yes, process now",
                ),
            Action::post("reset", "Reset status", "/playlists/reset")
                .icon(Icon::RotateCcw)
                .confirm(
                    "Reset status",
                    Some(
                        "Reset status for the selected Sources so they can be processed again. Only perform this action if you are having problems with the source syncing.",
                    ),
                    "Yes, reset now",
                ),
            Action::delete("delete", "Delete selected", "/playlists").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        // `ListPlaylists`: quicker while a sync runs
        poll: Some(if syncing { 3 } else { 10 }),
        select_all: None,
        filters: Vec::new(),
        empty: "No sources".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The table's columns. Proxy is only for users who may use the proxy (`canUseProxy()`).
fn columns(proxy: bool) -> Vec<Column> {
    let mut columns = vec![
        Column::text("id", "ID").sortable().toggleable(),
        Column::text("name", "Name").sortable(),
        Column::text("url", "Playlist URL").hidden(),
        Column::text("user_info", "Provider Streams").hidden(),
        Column::text("available_streams", "Proxy Streams")
            .sortable()
            .toggleable()
            .tooltip("Total streams available for this playlist (∞ indicates no limit)"),
        Column::text("groups_count", "Groups").sortable().toggleable(),
        Column::text("live_channels_count", "Live").sortable().toggleable(),
        Column::text("vod_channels_count", "VOD").sortable().toggleable(),
        Column::text("series_count", "Series").sortable().toggleable(),
        Column::badge("status", "Status").sortable().toggleable().colors(&[
            ("Pending", Tone::Gray),
            ("Processing", Tone::Warning),
            ("Completed", Tone::Success),
            ("Failed", Tone::Danger),
            ("Cancelled", Tone::Gray),
        ]),
        Column::progress("progress", "Live Sync").sortable().toggleable(),
        Column::progress("vod_progress", "VOD Sync").sortable().toggleable(),
        Column::progress("series_progress", "Series Sync")
            .sortable()
            .toggleable(),
    ];
    if proxy {
        columns.push(
            Column::toggle("enable_proxy", "Proxy", "/playlists/{key}/flags")
                .sortable()
                .toggleable(),
        );
    }
    columns.extend([
        Column::toggle("auto_sync", "Auto Sync", "/playlists/{key}/flags")
            .sortable()
            .toggleable(),
        Column::text("synced", "Last Synced").sortable().toggleable(),
        Column::text("sync_interval", "Next Sync").sortable().toggleable(),
        Column::text("sync_time", "Sync Time").sortable().toggleable(),
        Column::text("exp_date", "Expiry Date").hidden(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]);
    columns
}

/// A playlist's row: its cells, and the actions it offers.
async fn row(
    playlist: &Playlist,
    processing: bool,
    formatted: &impl Fn(Option<Timestamp>) -> Option<String>,
    format_zoned: &impl Fn(&ZonedDateTime) -> String,
    timezone: &TimeZone,
) -> laravel::Result<Row> {
    let source = playlist.source_type.as_deref().unwrap_or_default();
    let media_server = MEDIA_SERVER_SOURCES.contains(&source);
    let (provider_streams, provider_active) = provider_streams(playlist).await?;

    let mut row = Row::new(playlist.id.to_string())
        .cell("id", playlist.id)
        .cell("name", playlist.name.clone())
        .cell("url", playlist.url.clone())
        .cell("user_info", provider_streams)
        .cell(
            "available_streams",
            match playlist.available_streams {
                0 => "∞".to_owned(),
                streams => streams.to_string(),
            },
        )
        .description(
            "available_streams",
            lang::trans("Active: :count", &[("count", &active_streams(playlist).await?)]),
        )
        .cell("groups_count", playlist.groups.count())
        .cell("live_channels_count", playlist.live_channels.count())
        .description("live_channels_count", enabled(playlist.enabled_live_channels.count()))
        .cell("vod_channels_count", playlist.vod_channels.count())
        .description("vod_channels_count", enabled(playlist.enabled_vod_channels.count()))
        .cell("series_count", playlist.series.count())
        .description("series_count", enabled(playlist.enabled_series.count()))
        .cell("status", status_label(&playlist.status))
        .cell("progress", playlist.progress)
        .cell("vod_progress", playlist.vod_progress)
        .cell("series_progress", playlist.series_progress)
        .cell("enable_proxy", playlist.enable_proxy)
        .cell("auto_sync", playlist.auto_sync)
        .cell("synced", formatted(playlist.synced))
        .cell(
            "sync_interval",
            next_sync(playlist, timezone).map_or_else(|| "N/A".to_owned(), |next| format_zoned(&next)),
        )
        .cell("sync_time", playlist.sync_time.map(sync_time))
        .cell("exp_date", expiry(playlist, timezone))
        .cell("created_at", formatted(playlist.created_at))
        .cell("updated_at", formatted(playlist.updated_at))
        .value("name", playlist.name.clone());
    if let Some(active) = provider_active {
        row = row.description("user_info", active);
    }
    if let Some(description) = name_description(playlist, source).await? {
        row = row.description("name", description);
    }
    if playlist.status == "processing" || media_server {
        row = row.unselectable();
    }

    row = row.actions(&offered_actions(playlist));
    for name in disabled_actions(processing) {
        row = row.disable(name);
    }
    // Proxy is required with provider profiles on
    if playlist.profiles_enabled {
        row = row.disable("enable_proxy");
    }
    Ok(row)
}

/// The "Source Actions" a source offers, as each action's `hidden()` and `visible()` leave it.
fn offered_actions(playlist: &Playlist) -> Vec<&'static str> {
    let source = playlist.source_type.as_deref().unwrap_or_default();
    let network = playlist.is_network_playlist;
    let media_server = MEDIA_SERVER_SOURCES.contains(&source);
    let aiostreams = source == "aiostreams";
    let standard = !network && !media_server;
    let xtream = playlist.xtream && !network;
    let offered = [
        ("process", !network && !media_server),
        ("sync_media", !network && media_server),
        ("reset_processing", standard),
        ("process_series", xtream),
        ("process_vod", xtream),
        ("fetch_tmdb_series", xtream),
        ("fetch_tmdb_vod", xtream),
        (
            "create_merged_with_local_media",
            playlist.prefer_media_server_sources && !network && !media_server,
        ),
        ("download_m3u", !aiostreams),
        ("download_epg", !aiostreams),
        ("download_epg_gzip", !aiostreams),
        ("hdhr", !network && !aiostreams),
        ("duplicate", standard),
        ("copy_changes", standard),
        ("migrate_provider", standard),
        ("sync_logs", standard),
        ("sync_runs", standard),
        ("reset", standard),
        ("purge_series", playlist.xtream),
        ("delete", true),
        ("edit", true),
        ("manage", true),
        ("sports", true),
        ("view", true),
    ];
    offered
        .iter()
        .filter(|(_, shown)| *shown)
        .map(|(name, _)| *name)
        .collect()
}

/// The offered actions shown but not usable: syncs and deletes wait while it processes.
fn disabled_actions(processing: bool) -> Vec<&'static str> {
    let mut disabled = Vec::new();
    if processing {
        disabled.extend(["process", "sync_media", "process_series", "process_vod", "delete"]);
    } else {
        disabled.push("reset_processing");
    }
    disabled
}

/// The edit page's "Source Actions" (`getHeaderActions()`): the list's menu for the source,
/// less its own links (the public URL, sync logs and runs, purge), and a delete that goes back
/// to the list.
pub(super) fn header_actions(playlist: &Playlist) -> Action {
    const HEADER: [&str; 15] = [
        "process",
        "sync_media",
        "process_series",
        "process_vod",
        "fetch_tmdb_series",
        "fetch_tmdb_vod",
        "create_merged_with_local_media",
        "reset_processing",
        "download_m3u",
        "download_epg",
        "download_epg_gzip",
        "hdhr",
        "duplicate",
        "reset",
        "delete",
    ];
    let processing = is_processing(playlist);
    // Its Reset Processing State shows only while processing (`visible()`)
    let offered: Vec<&str> = offered_actions(playlist)
        .into_iter()
        .filter(|name| HEADER.contains(name) && (processing || *name != "reset_processing"))
        .collect();
    let mut group =
        playlist_actions(Vec::new()).for_record(&playlist.id.to_string(), &offered, &disabled_actions(processing));
    for action in &mut group.children {
        if action.name == "delete" {
            action.url.push_str("?to=index");
        }
    }
    group
}

/// The "Source Actions" menu (`getPlaylistActionSchema()`), less what isn't ported yet.
fn playlist_actions(copy_targets: Vec<(String, String)>) -> Action {
    let metadata = |name: &str, label: &str, url: &str, help: &str, description: &str| {
        Action::post(name, label, url)
            .icon(Icon::Download)
            .confirm(label, Some(description), "Yes, process now")
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(help))
    };
    // `FetchTmdbIdsForGroupsAction::makeForPlaylist()`
    let tmdb_fetch = |name: &str, label: &str, url: &str, help: &str, description: &str| {
        Action::post(name, label, url)
            .icon(Icon::Search)
            .confirm(label, Some(description), "Yes, fetch metadata now")
            .field(Field::toggle("overwrite_existing", "Overwrite Existing Metadata").help(help))
    };
    // Its sections (`ModalActionGroup::section()`)
    let processing = Action::section(
        "Processing",
        vec![
            Action::post("process", "Sync and Process", "/playlists/{key}/process")
                .icon(Icon::RefreshCw)
                .confirm("Sync and Process", Some("Process source now?"), "Yes, sync now"),
            Action::post("sync_media", "Sync and Process", "/playlists/{key}/process")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Sync and Process",
                    Some(
                        "Sync content from the media server now? This will fetch all movies, series, and episodes from your media server library.",
                    ),
                    "Yes, sync now",
                ),
            Action::post("reset_processing", "Reset Processing State", "/playlists/{key}/reset-processing")
                .icon(Icon::RotateCcw)
                .confirm(
                    "Reset Processing State",
                    Some("This will clear any stuck processing locks and allow new syncs to run. Use this if syncs appear stuck."),
                    "Reset",
                ),
            metadata(
                "process_series",
                "Fetch Provider Series Metadata",
                "/playlists/{key}/process-series",
                "Overwrite existing metadata? Episodes and seasons will always be fetched/updated.",
                "Fetch Series metadata for this source now? Only enabled Series will be included.",
            ),
            metadata(
                "process_vod",
                "Fetch Provider VOD Metadata",
                "/playlists/{key}/process-vod",
                "Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.",
                "Fetch VOD metadata for this source now? Only enabled VOD channels will be included.",
            ),
            tmdb_fetch(
                "fetch_tmdb_series",
                "Fetch TMDB Series Metadata",
                "/playlists/{key}/fetch-tmdb-series",
                "Overwrite existing TMDB metadata? If disabled, only series missing metadata are fetched.",
                "Search TMDB for matching TV series and fetch full metadata (plot, artwork, cast, genres, seasons and episodes) plus TMDB, TVDB and IMDB IDs for the enabled series in this source? This also enables Trash Guides compatibility for Sonarr.",
            ),
            tmdb_fetch(
                "fetch_tmdb_vod",
                "Fetch TMDB VOD Metadata",
                "/playlists/{key}/fetch-tmdb-vod",
                "Overwrite existing TMDB metadata? If disabled, only items missing metadata are fetched.",
                "Search TMDB for matching movies and fetch full metadata (plot, artwork, cast, genres) plus TMDB and IMDB IDs for the enabled VOD channels in this source? This also enables Trash Guides compatibility for Radarr.",
            ),
            Action::post(
                "create_merged_with_local_media",
                "Create Merged Playlist with Local Media",
                "/playlists/{key}/merge-with-local-media",
            )
            .icon(Icon::Layers)
            .confirm(
                "Create Merged Playlist with Local Media",
                Some(
                    "Creates a new merged playlist containing this playlist plus your media server libraries. Local items this playlist already matches are not listed twice. Assign your auths to the new playlist to start using it; this playlist and its auths are not changed.",
                ),
                "Create",
            ),
        ],
    );
    let downloads = Action::section(
        "Downloads & Links",
        vec![
            Action::link("download_m3u", "Download M3U", "/playlists/{key}/links/m3u").icon(Icon::Download),
            Action::link("download_epg", "Download EPG", "/playlists/{key}/links/epg").icon(Icon::Download),
            Action::link(
                "download_epg_gzip",
                "Download EPG (Gzip)",
                "/playlists/{key}/links/epg-gzip",
            )
            .icon(Icon::Download),
            Action::link("hdhr", "HDHomeRun URL", "/playlists/{key}/links/hdhr").icon(Icon::ExternalLink),
        ],
    );
    let management = Action::section(
        "Source Management",
        vec![
            Action::post("duplicate", "Duplicate", "/playlists/{key}/duplicate")
                .icon(Icon::Copy)
                .confirm("Duplicate", Some("Duplicate source now?"), "Yes, duplicate now")
                .field(
                    Field::text("name", "Source name")
                        .required()
                        .help("This will be the name of the duplicated source."),
                ),
            copy_changes_action(copy_targets),
            Action::visit(
                "migrate_provider",
                "Migrate Provider",
                "/playlists/{key}/migrate-provider",
            )
            .icon(Icon::ArrowLeftRight),
            Action::visit("sync_logs", "View Sync Logs", "/playlists/{key}/playlist-sync-statuses")
                .icon(Icon::ScrollText),
            Action::visit("sync_runs", "View Sync Runs", "/playlists/{key}/sync-runs").icon(Icon::History),
        ],
    );
    let reset = Action::section(
        "Reset & Delete",
        vec![
            Action::post("reset", "Reset status", "/playlists/{key}/reset")
                .icon(Icon::RotateCcw)
                .confirm(
                    "Reset status",
                    Some(
                        "Reset source status so it can be processed again. Only perform this action if you are having problems with the source syncing.",
                    ),
                    "Yes, reset now",
                ),
            Action::post("purge_series", "Purge Series", "/playlists/{key}/purge-series")
                .icon(Icon::Trash2)
                .variant(Variant::Destructive)
                .confirm(
                    "Purge Series",
                    Some("This action will permanently delete all series associated with the source. Proceed with caution."),
                    "Purge now",
                ),
            Action::delete("delete", "Delete", "/playlists/{key}").confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
    );
    Action::group(
        "actions",
        "Source Actions",
        [processing, downloads, management, reset].concat(),
    )
    .icon(Icon::Ellipsis)
    .modal()
}

/// "Copy Changes": the target, how channels match, and what's copied.
fn copy_changes_action(targets: Vec<(String, String)>) -> Action {
    let choices = |options: &[(&str, &str)]| -> Vec<Choice> {
        options.iter().map(|(value, label)| Choice::new(value, label)).collect()
    };
    Action::post("copy_changes", "Copy Changes", "/playlists/{key}/copy-changes")
        .icon(Icon::ClipboardCopy)
        .confirm(
            "Copy Changes",
            Some("Select the target playlist and channel attributes to copy"),
            "Copy now",
        )
        .field(Field::select("target_playlist_id", "Target Playlist", targets).required())
        .field(
            Field::multi_select(
                "channel_match_attributes",
                "Channel Match Attributes",
                choices(&[
                    ("name", "Name"),
                    ("title", "Title"),
                    ("url", "URL"),
                    ("stream_id", "TVG-ID/Stream ID"),
                    ("station_id", "Station ID (tvc-guide-stationid)"),
                    ("logo_internal", "Logo (tvg-logo)"),
                    ("channel", "Channel Number (tvg-chno/num)"),
                ]),
            )
            .required()
            .default("url")
            .info("Select the channel attributes to match channels between the source and target playlists. Channels will be matched based on these attributes. If multiple attributes are selected, all must match for a channel to be considered the same."),
        )
        .field(
            Field::toggle("create_missing_channels", "Create Missing Channels")
                .info("If enabled, missing channels will be created in the target playlist. If disabled, only existing matched channels will be updated."),
        )
        .field(
            Field::toggle("all_attributes", "All Attributes")
                .on()
                .info("If enabled, all channel attributes will be copied to the target playlist. If disabled, only the selected attributes below will be copied."),
        )
        .field(
            Field::multi_select(
                "channel_attributes",
                "Channel Attributes to Copy",
                choices(&[
                    ("enabled", "Enabled Status"),
                    ("name", "Name"),
                    ("title", "Title"),
                    ("logo_internal", "Logo (tvg-logo)"),
                    ("stream_id", "TVG-ID/Stream ID"),
                    ("station_id", "Station ID (tvc-guide-stationid)"),
                    ("group", "Group (group-title)"),
                    ("shift", "Shift (tvg-shift)"),
                    ("channel", "Channel Number (tvg-chno/num)"),
                    ("sort", "Sort Order"),
                ]),
            )
            .required()
            .help("Select the channel attributes you want to copy to the target playlist.")
            .visible_when_equals("all_attributes", false),
        )
        .field(
            Field::toggle("overwrite", "Overwrite Existing Attributes")
                .on()
                .info("If enabled, existing custom attributes in the target playlist will be overwritten. If disabled, only empty custom attributes will be updated."),
        )
}

/// `Playlist::isMediaServerPlaylist()`.
pub(super) fn is_media_server(playlist: &Playlist) -> bool {
    MEDIA_SERVER_SOURCES.contains(&playlist.source_type.as_deref().unwrap_or_default())
}

/// `User::canUseProxy()`.
pub(super) fn can_use_proxy(user: &User) -> bool {
    crate::xtream::features::proxy_integration_enabled() && user.has_permission("use_proxy")
}

/// `Playlist::isProcessing()`: any of its processing flags on.
fn is_processing(playlist: &Playlist) -> bool {
    match &playlist.processing {
        Some(Value::Object(flags)) => flags.values().any(|flag| flag == &Value::Bool(true)),
        Some(Value::Array(flags)) => flags.iter().any(|flag| flag == &Value::Bool(true)),
        _ => false,
    }
}

fn enabled(count: u64) -> String {
    lang::trans("Enabled: :count", &[("count", &count)])
}

/// `Playlist::nextScheduledSyncAfter(now())`, while auto sync is on.
fn next_sync(playlist: &Playlist, timezone: &TimeZone) -> Option<ZonedDateTime> {
    playlist
        .auto_sync
        .then(|| crate::support::cron::next_sync(&playlist.sync_interval, timezone))
        .flatten()
}

/// The account's expiry (`toDayDateTimeString()`), for an Xtream playlist that has one.
fn expiry(playlist: &Playlist, timezone: &TimeZone) -> String {
    let expires = playlist
        .xtream_status
        .as_ref()
        .filter(|_| playlist.xtream)
        .and_then(|status| status.get("user_info")?.get("exp_date"))
        .and_then(|exp| match exp {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        })
        .filter(|exp| *exp != 0)
        .and_then(|exp| Timestamp::from_second(exp).ok());
    expires.map_or_else(
        || "N/A".to_owned(),
        |at| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "D, M j, Y g:i A"),
    )
}

/// The name's second line: a network playlist, or the integration a media server one syncs.
async fn name_description(playlist: &Playlist, source: &str) -> laravel::Result<Option<String>> {
    if playlist.is_network_playlist {
        return Ok(Some(lang::trans("Network Playlist", &[])));
    }
    if !["local_media", "emby", "jellyfin", "aiostreams"].contains(&source) {
        return Ok(None);
    }
    let Some(integration) = MediaServerIntegration::query()
        .filter(MediaServerIntegration::playlist_id.eq(playlist.id))
        .first()
        .await?
    else {
        return Ok(None);
    };
    let prefix = match (source, integration.kind.as_str()) {
        ("local_media", "webdav") => "WebDav",
        ("local_media", _) => "Local Media",
        _ => "Integration",
    };
    Ok(Some(format!("{prefix}: {}", integration.name)))
}

/// The proxy's active streams for the playlist, cached for 5 seconds as the panel did.
async fn active_streams(playlist: &Playlist) -> laravel::Result<i64> {
    let uuid = playlist.uuid.clone();
    cache::remember(
        &format!("active_streams_{}", playlist.id),
        5.seconds(),
        async move || Ok(crate::proxy::client::playlist_active_streams(&uuid).await),
    )
    .await
}

/// "Provider Streams": the profiles' pooled capacity, or the account's connection limit, and
/// what's active of it.
async fn provider_streams(playlist: &Playlist) -> laravel::Result<(Value, Option<String>)> {
    if playlist.profiles_enabled {
        let (capacity, active, profiles) = pool_status(playlist.id).await?;
        let shown = if capacity > 0 { json!(capacity) } else { json!("N/A") };
        let description = lang::trans(
            "Active: :active (:count profiles)",
            &[("active", &active), ("count", &profiles)],
        );
        return Ok((shown, Some(description)));
    }
    if playlist.xtream {
        let status =
            crate::playlist::xtream_account::current_status(playlist.id, playlist.xtream_status.as_ref()).await?;
        let user_info = status.as_ref().and_then(|status| status.get("user_info"));
        let max = user_info
            .and_then(|info| info.get("max_connections"))
            .cloned()
            .unwrap_or_else(|| json!("N/A"));
        let active = user_info
            .and_then(|info| info.get("active_cons"))
            .map_or_else(|| "0".to_owned(), crate::support::json::to_string);
        return Ok((max, Some(lang::trans("Active: :count", &[("count", &active)]))));
    }
    Ok((json!("N/A"), None))
}

/// The source's streaming tiles on their own, which its view page polls so they stay current.
pub async fn streaming(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Json<Vec<Stat>>> {
    let playlist = find(&user, id).await?;
    Ok(Json(streaming_stats(&playlist).await?))
}

/// `PlaylistInfo`'s streaming tiles: the proxy's streams against the source's limit while it's
/// proxied, and the provider's connections and expiry for an Xtream or pooled source.
async fn streaming_stats(playlist: &Playlist) -> laravel::Result<Vec<Stat>> {
    let mut stats = Vec::new();
    if playlist.enable_proxy {
        let active = active_streams(playlist).await?;
        let limit = i64::from(playlist.available_streams);
        stats.push(Stat {
            label: lang::get("Proxy Streams"),
            value: match limit {
                0 => format!("{active}/∞"),
                limit => format!("{active}/{limit}"),
            },
            description: if limit > 0 && active >= limit {
                lang::get("Limit reached")
            } else {
                lang::trans("Active: :count", &[("count", &active)])
            },
            icon: Icon::Signal,
        });
    }
    if !playlist.xtream && !playlist.profiles_enabled {
        return Ok(stats);
    }
    let (max, active) = provider_streams(playlist).await?;
    stats.push(Stat {
        label: lang::get("Provider Streams"),
        value: crate::support::json::to_string(&max),
        description: active.unwrap_or_default(),
        icon: Icon::Server,
    });
    let timezone = GeneralSettings::load().await?.timezone();
    if let Some(expires) = provider_expiry(playlist, &timezone).await {
        let remaining = expires.as_second() - laravel::now().timestamp().as_second();
        let days = (remaining as f64 / 86_400.0).round() as i64;
        stats.push(Stat {
            label: lang::get("Expires"),
            value: match days {
                0 => lang::get("Today"),
                days if days < 0 => lang::choice(":count day ago|:count days ago", -days, &[("count", &-days)]),
                days => lang::choice(":count day|:count days", days, &[("count", &days)]),
            },
            description: php_date_format::format(&expires.to_zoned_datetime(timezone), "M j, Y g:i A"),
            icon: Icon::CalendarClock,
        });
    }
    Ok(stats)
}

/// When the provider account expires: the earliest of a pool's profiles, else the source's
/// own stored status.
async fn provider_expiry(playlist: &Playlist, timezone: &TimeZone) -> Option<Timestamp> {
    if playlist.profiles_enabled {
        let profiles = PlaylistProfile::query()
            .filter(PlaylistProfile::playlist_id.eq(playlist.id))
            .get()
            .await
            .ok()?;
        let mut earliest: Option<Timestamp> = None;
        for profile in profiles {
            let info = profile.cached_provider_info().await;
            if let Some(expires) = crate::playlist::profiles::expires_at(Some(&info), timezone) {
                earliest = Some(earliest.map_or(expires, |earliest| earliest.min(expires)));
            }
        }
        if earliest.is_some() {
            return earliest;
        }
    }
    let status = crate::playlist::xtream_account::current_status(playlist.id, playlist.xtream_status.as_ref())
        .await
        .ok()
        .flatten();
    crate::playlist::profiles::expires_at(status.as_ref(), timezone)
}

/// `ProfileService::getPoolStatus()`'s totals: the enabled profiles' capacity and active
/// streams, and how many profiles there are, cached for 5 seconds as the panel did.
async fn pool_status(playlist_id: i64) -> laravel::Result<(i64, i64, usize)> {
    cache::remember(
        &format!("pool_status_totals_{playlist_id}"),
        5.seconds(),
        async move || {
            let profiles = PlaylistProfile::query()
                .filter(PlaylistProfile::playlist_id.eq(playlist_id))
                .get()
                .await?;
            let Some(pool) = Pool::query().find(playlist_id).await? else {
                return Ok((0, 0, 0));
            };
            let counts = profiles::pool_counts(&pool, &profiles).await;
            let (mut capacity, mut active) = (0, 0);
            for profile in profiles.iter().filter(|profile| profile.enabled) {
                capacity += profile.effective_max_streams().await;
                active += counts.get(&profile.id.to_string()).copied().unwrap_or(0);
            }
            Ok((capacity, active, profiles.len()))
        },
    )
    .await
}

/// One of the user's sources.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Playlist> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .find(id)
        .await?
        .or_abort(404)
}

/// A record route's source, or for `create` the unsaved one the create form starts from (so
/// the form's lookups and connection tests work before it's saved).
pub(super) async fn find_or_new(user: &User, record: &str) -> laravel::Result<Playlist> {
    if record == "create" {
        return new_source(user).await;
    }
    let id = record.parse().ok().or_abort(404)?;
    find(user, id).await
}

/// A source's record path, `/playlists/create` while it's still unsaved.
pub(super) fn record_path(playlist: &Playlist) -> String {
    if playlist.id == 0 {
        "/playlists/create".to_owned()
    } else {
        format!("/playlists/{}", playlist.id)
    }
}

/// An unsaved source with the create form's defaults (`PlaylistResource::getFormSteps()`'s
/// `default()`s over the table's own).
pub(in crate::http::handlers::ui) async fn new_source(user: &User) -> laravel::Result<Playlist> {
    let settings = GeneralSettings::load().await?;
    Ok(Playlist {
        id: 0,
        uuid: crate::support::strings::ordered_uuid(app_time::instant()),
        user_id: Some(user.id),
        name: String::new(),
        url: None,
        status: "pending".to_owned(),
        sync_time: None,
        channels: 0,
        synced: None,
        errors: None,
        auto_merge_config: None,
        auto_sync_to_custom_config: None,
        progress: 100.0,
        vod_progress: 100.0,
        series_progress: 100.0,
        preserve_vod_metadata: false,
        prefer_media_server_sources: false,
        import_prefs: None,
        auto_merge_channels_enabled: false,
        auto_merge_deactivate_failover: false,
        url_find_replace_rules: None,
        find_replace_rules: None,
        channel_enable_rules: None,
        sort_alpha_config: None,
        enable_channels: false,
        enable_vod_channels: false,
        enable_series: false,
        auto_probe_streams: false,
        auto_probe_streams_only_unprobed: true,
        auto_probe_streams_include_disabled: false,
        auto_probe_vod_streams: false,
        auto_probe_vod_streams_only_unprobed: true,
        auto_probe_vod_streams_include_disabled: false,
        auto_probe_vod_streams_retry_failed_days: 7,
        auto_probe_vod_streams_failure_threshold: 80,
        auto_probe_series_scope: "all".to_owned(),
        probe_use_batching: false,
        probe_timeout: 15,
        auto_fetch_series_metadata: Some(false),
        auto_sync_series_stream_files: false,
        include_series_in_m3u: Some(false),
        preserve_series_metadata: false,
        auto_fetch_vod_metadata: false,
        auto_sync_vod_stream_files: false,
        include_vod_in_m3u: Some(false),
        reclassify_vod_groups_to_tmdb_genres: false,
        reclassify_series_categories_to_tmdb_genres: false,
        dynamic_groups_config: None,
        aiostreams_integration_id: None,
        processing: None,
        auto_sync: true,
        sync_interval: String::new(),
        xtream: false,
        xtream_config: Some(serde_json::json!({"output": "ts", "import_epg": true})),
        xtream_fallback_urls: None,
        xtream_status: None,
        enable_proxy: false,
        available_streams: 0,
        hdhr_enabled: true,
        m3u_enabled: true,
        xapi_enabled: true,
        xmltv_enabled: true,
        sync_logs_enabled: true,
        auto_sort: true,
        auto_sort_groups: true,
        auto_sort_categories: false,
        disable_catchup: false,
        disable_m3u_xtream_format: false,
        output_tvg_type: false,
        auto_channel_increment: false,
        force_channel_numbering: false,
        channel_start: 1,
        sort_by_channel_number: false,
        enable_logo_proxy: false,
        streams: 0,
        server_timezone: None,
        strict_live_ts: None,
        use_sticky_session: None,
        stream_profile_id: None,
        vod_stream_profile_id: None,
        custom_headers: None,
        share_cache_across_playlists: settings.bool("default_share_cache_across_playlists", false),
        cache_retention_mode: None,
        cache_prefetch_episodes: 0,
        cache_prefetch_keep_days: 3,
        dummy_epg: false,
        id_channel_by: "stream_id".to_owned(),
        dummy_epg_category: false,
        dummy_epg_length: Some("120".to_owned()),
        dummy_epg_days: 5,
        dummy_epg_fallback_order: None,
        source_type: None,
        uploads: None,
        user_agent: Some("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36".to_owned()),
        disable_ssl_verification: false,
        profiles_enabled: false,
        bypass_provider_limits: false,
        enable_provider_affinity: false,
        profiles_redirect: !can_use_proxy(user),
        profiles_redirect_poll_provider: true,
        profiles_redirect_cache_seconds: 10,
        profiles_redirect_hold_seconds: 3600,
        is_network_playlist: false,
        short_urls_enabled: false,
        short_urls: None,
        backup_before_sync: false,
        auto_resync_on_failure: true,
        auto_resync_retries: 3,
        default_auth_mode: "uuid".to_owned(),
        default_auth_password: None,
        internal_auth_secret: None,
        created_at: None,
        updated_at: None,
        groups: Default::default(),
        series: Default::default(),
        enabled_series: Default::default(),
        live_channels: Default::default(),
        enabled_live_channels: Default::default(),
        vod_channels: Default::default(),
        enabled_vod_channels: Default::default(),
        __connection: Default::default(),
    })
}

/// The user's sources the keys name.
async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<Playlist>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id) & Playlist::id.is_in(ids))
        .get()
        .await
}

/// "Sync and Process".
pub async fn process(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::process(&playlist, fresh_timestamp().await?).await?;
    // The panel's message names Emby, Jellyfin and AIOStreams (not Plex) as media servers
    if ["emby", "jellyfin", "aiostreams"].contains(&playlist.source_type.as_deref().unwrap_or_default()) {
        toast(
            "success",
            "Media server sync started",
            Some(&lang::trans(
                "Media server content is being synced in the background. Depending on the size of your library, this may take several minutes. You will be notified on completion.",
                &[],
            )),
        )?;
    } else {
        toast(
            "success",
            "Source is processing",
            Some(&lang::trans(
                "Source is being processed in the background. Depending on the size of your source, this may take a while. You will be notified on completion.",
                &[],
            )),
        )?;
    }
    Ok(Redirect::back())
}

/// "Process selected".
pub async fn process_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for playlist in selected(&user, &input.keys).await? {
        actions::process(&playlist, now).await?;
    }
    toast(
        "success",
        "Selected sources are processing",
        Some(&lang::trans(
            "The selected sources are being processed in the background. Depending on the size of your source, this may take a while.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Reset status".
pub async fn reset(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::reset(&playlist, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Source status reset",
        Some(&lang::trans("Source status has been reset.", &[])),
    )?;
    Ok(Redirect::back())
}

/// "Reset status" for the selected sources.
pub async fn reset_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for playlist in selected(&user, &input.keys).await? {
        actions::reset(&playlist, now).await?;
    }
    toast(
        "success",
        "Source status reset",
        Some(&lang::trans("Status has been reset for the selected Sources.", &[])),
    )?;
    Ok(Redirect::back())
}

/// "Reset Processing State".
pub async fn reset_processing(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::reset_processing(&playlist, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Processing state reset",
        Some(&lang::trans(
            "The source is no longer processing. You can now run new syncs.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct MetadataFetch {
    #[serde(default)]
    overwrite_existing: bool,
}

/// "Fetch Provider Series Metadata".
pub async fn process_series(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataFetch>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::fetch_metadata(&playlist, true, input.overwrite_existing, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Source is fetching metadata for Series",
        Some(&lang::trans(
            "Source Series are being processed in the background. Depending on the number of enabled Series, this may take a while. You will be notified on completion.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch Provider VOD Metadata".
pub async fn process_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataFetch>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::fetch_metadata(&playlist, false, input.overwrite_existing, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Source is fetching metadata for VOD channels",
        Some(&lang::trans(
            "Source VOD channels are being processed in the background. Depending on the number of enabled VOD channels, this may take a while. You will be notified on completion.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Fetch TMDB Series Metadata" (`FetchTmdbIdsForGroupsAction::makeForPlaylist('series')`).
pub async fn fetch_tmdb_series(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataFetch>,
) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, id, false, input.overwrite_existing).await
}

/// "Fetch TMDB VOD Metadata" (`FetchTmdbIdsForGroupsAction::makeForPlaylist('vod')`).
pub async fn fetch_tmdb_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MetadataFetch>,
) -> laravel::Result<Redirect> {
    fetch_tmdb(&user, id, true, input.overwrite_existing).await
}

/// `FetchTmdbMetadata` for one playlist, once a TMDB API key is set (`guardApiKey()`).
async fn fetch_tmdb(user: &User, id: i64, is_vod: bool, overwrite_existing: bool) -> laravel::Result<Redirect> {
    let playlist = find(user, id).await?;
    let has_key = GeneralSettings::load()
        .await?
        .string("tmdb_api_key")
        .is_some_and(|key| !key.is_empty());
    if !has_key {
        toast(
            "error",
            "TMDB API Key Required",
            Some(&lang::trans(
                "Please configure your TMDB API key in Settings > TMDB before using this feature.",
                &[],
            )),
        )?;
        return Ok(Redirect::back());
    }
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(TmdbLookup {
            scope: Scope {
                vod_playlist_id: is_vod.then_some(playlist.id),
                series_playlist_id: (!is_vod).then_some(playlist.id),
                ..Scope::default()
            },
            overwrite_existing,
            user_id: Some(user.id),
            ..TmdbLookup::default()
        })],
    }
    .dispatch()
    .await?;
    let body = if is_vod {
        "Only enabled VOD channels in this source will be processed. You will be notified when it is complete."
    } else {
        "Only enabled series in this source will be processed. You will be notified when it is complete."
    };
    toast("success", "TMDB metadata fetch started", Some(&lang::trans(body, &[])))?;
    Ok(Redirect::back())
}

/// "Create Merged Playlist with Local Media" (`CreateMergedWithLocalMediaAction`).
pub async fn merge_with_local_media(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    laravel::abort_if(
        !playlist.prefer_media_server_sources || playlist.is_network_playlist || is_media_server(&playlist),
        404,
    )?;
    if let Some(existing) = source_match::find_merged_with_local_media(&playlist).await? {
        toast(
            "info",
            "Merged playlist already exists",
            Some(&lang::trans(
                "\":name\" already merges this playlist with your media server libraries.",
                &[("name", &existing.name)],
            )),
        )?;
        return Ok(Redirect::back());
    }
    match source_match::create_merged_with_local_media(&playlist, fresh_timestamp().await?).await? {
        None => toast(
            "warning",
            "No media server integrations available",
            Some(&lang::trans(
                "Enable an Emby, Jellyfin, Plex, or local media integration that has synced a playlist, then try again.",
                &[],
            )),
        )?,
        Some(merged) => toast(
            "success",
            "Merged playlist created",
            Some(&lang::trans(
                "\":name\" was created. Assign auths to it to start using it.",
                &[("name", &merged.name)],
            )),
        )?,
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Duplicate {
    #[validate(required)]
    name: String,
}

/// "Duplicate".
pub async fn duplicate(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Duplicate>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::duplicate(&playlist, input.name).await?;
    toast(
        "success",
        "Source is being duplicated",
        Some(&lang::trans(
            "Source is being duplicated in the background. You will be notified on completion.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Copy Changes" (`CopyPlaylistChanges`).
#[laravel::input]
#[validate(anyone)]
pub struct CopyChanges {
    #[validate(required, label = "Target Playlist")]
    target_playlist_id: Option<String>,
    #[serde(default)]
    #[validate(required, label = "Channel Match Attributes")]
    channel_match_attributes: Vec<String>,
    #[serde(default)]
    create_missing_channels: bool,
    #[serde(default)]
    all_attributes: bool,
    #[serde(default)]
    #[validate(required_if(all_attributes, false), label = "Channel Attributes to Copy")]
    channel_attributes: Vec<String>,
    #[serde(default)]
    overwrite: bool,
}

/// "Copy Changes": onto another of the user's playlists.
pub async fn copy_changes(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CopyChanges>,
) -> laravel::Result<Redirect> {
    let source = find(&user, id).await?;
    let target_id = input
        .target_playlist_id
        .as_deref()
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|target| *target != source.id);
    let target = match target_id {
        Some(target_id) => {
            Playlist::query()
                .filter(Playlist::user_id.eq(user.id))
                .find(target_id)
                .await?
        }
        None => None,
    };
    let Some(target) = target else {
        laravel::validation::invalid!(target_playlist_id => lang::trans(
            "The selected :attribute is invalid.",
            &[("attribute", &lang::trans("Target Playlist", &[]))],
        ));
    };
    actions::copy_changes(
        &source,
        &target,
        &actions::CopyChoices {
            attributes: input.channel_attributes,
            all_attributes: input.all_attributes,
            match_attributes: input.channel_match_attributes,
            create_missing_channels: input.create_missing_channels,
            overwrite: input.overwrite,
        },
    )
    .await?;
    toast(
        "success",
        "Source settings are being copied",
        Some(&lang::trans(
            "Source settings are being copied in the background. You will be notified on completion.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Purge Series". The panel said nothing after it.
pub async fn purge_series(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    actions::purge_series(&playlist).await?;
    Ok(Redirect::back())
}

/// The source's M3U, EPG (plain or gzipped) or HDHomeRun URL (`PlaylistFacade::getUrls()`),
/// worked out when asked for rather than for every row.
pub async fn link(
    user: Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    request: Request,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    let output = playlist_output::find(Kind::Standard, playlist.id)
        .await?
        .or_abort(404)?;
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    let root = crate::http::base_url::root_url(&request);
    let urls = playlist_output::urls::urls(&output, &root, now).await?.or_abort(404)?;
    let url = match kind.as_str() {
        "m3u" => urls.m3u,
        "epg" => urls.epg,
        "epg-gzip" => Some(urls.epg_zip),
        "hdhr" => urls.hdhr,
        _ => None,
    };
    Ok(Redirect::to(url.or_abort(404)?))
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enable_proxy: Option<bool>,
    auto_sync: Option<bool>,
}

/// The Proxy and Auto Sync switches (`ToggleColumn`). Proxy is the user's only with the
/// proxy, and stays on while provider profiles are.
pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    let now = fresh_timestamp().await?;
    if let Some(value) = input.enable_proxy {
        laravel::abort_if(!can_use_proxy(&user) || playlist.profiles_enabled, 403)?;
        actions::set_flag(&playlist, actions::Flag::EnableProxy, value, now).await?;
    }
    if let Some(value) = input.auto_sync {
        let playlist = find(&user, id).await?;
        actions::set_flag(&playlist, actions::Flag::AutoSync, value, now).await?;
    }
    Ok(Redirect::back())
}

/// "Delete", which waits while the source processes.
pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    laravel::abort_if(is_processing(&playlist), 403)?;
    actions::delete(&playlist).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to("/playlists"),
        _ => Redirect::back(),
    })
}

/// "Delete selected": the selected sources that can be selected (not processing, not a
/// media server's).
pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    for playlist in selected(&user, &input.keys).await? {
        let media_server = MEDIA_SERVER_SOURCES.contains(&playlist.source_type.as_deref().unwrap_or_default());
        if playlist.status != "processing" && !media_server {
            actions::delete(&playlist).await?;
        }
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The source's view page (`ViewPlaylist`): Edit Playlist and its actions menu, its counts.
pub async fn show(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    find(&user, id).await?;
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(id))
        .with_count((
            Playlist::groups,
            Playlist::series,
            Playlist::enabled_series,
            Playlist::live_channels,
            Playlist::enabled_live_channels,
            Playlist::vod_channels,
            Playlist::enabled_vod_channels,
        ))
        .first()
        .await?
        .or_abort(404)?;
    let stats = vec![
        super::view::count(
            "Live Channels",
            playlist.live_channels.count(),
            Some(playlist.enabled_live_channels.count()),
            Icon::Tv,
        ),
        super::view::count(
            "VOD",
            playlist.vod_channels.count(),
            Some(playlist.enabled_vod_channels.count()),
            Icon::Film,
        ),
        super::view::count(
            "Series",
            playlist.series.count(),
            Some(playlist.enabled_series.count()),
            Icon::Video,
        ),
        super::view::count("Groups", playlist.groups.count(), None, Icon::Layers),
    ];
    let streaming = streaming_stats(&playlist).await?;
    let actions = vec![
        Action::visit("edit", "Edit Source", format!("/playlists/{id}/edit")).icon(Icon::Pencil),
        header_actions(&playlist),
    ];
    super::view::render(
        Kind::Standard,
        id,
        playlist.name.clone(),
        stats,
        streaming,
        actions,
        &request,
    )
    .await
}
