//! Merged Playlists (`MergedPlaylistResource`): the list, with each merge's group and content
//! counts and its Proxy switch, its links and deletes; the create and edit form in `form`, and
//! its source playlists (`PlaylistsRelationManager`) in `sources`.

pub(super) mod form;
mod sources;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;

use super::combined::{self, Kind};
use super::sources::can_use_proxy;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::{OutputMergedPlaylist, User};
use crate::playlist::output::channels::merged_channel_rules;
use crate::playlist::output::series::merged_series_condition;
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

const KIND: Kind = Kind::Merged;

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    route.get("/merged-playlists", index);
    route.delete("/merged-playlists", destroy_selected);
    route.get("/merged-playlists/create", form::create);
    route.post("/merged-playlists", form::store);
    route.get("/merged-playlists/{record}", show);
    route.get("/merged-playlists/{record}/edit", form::edit);
    route.put("/merged-playlists/{record}", form::update);
    route.delete("/merged-playlists/{record}", destroy);
    route.put("/merged-playlists/{record}/flags", flags);
    route.get("/merged-playlists/{record}/links/{kind}", link);
    route.post("/merged-playlists/{record}/playlists", sources::attach);
    route.delete("/merged-playlists/{record}/playlists", sources::detach_selected);
    route.put(
        "/merged-playlists/{record}/playlists/{playlist}",
        sources::content_types,
    );
    route.delete("/merged-playlists/{record}/playlists/{playlist}", sources::detach);
}

/// The merged playlists.
#[derive(Page)]
#[page("merged-playlists/Index")]
pub struct Index {
    table: Table,
}

const SORTABLE: &[&str] = &["id", "name", "enable_proxy", "created_at", "updated_at"];

/// A merge's counts (`withCount()`): its sources' groups, and the live channels, VOD and series
/// it outputs (by each source's toggles), with the enabled ones.
struct Counts {
    groups: u64,
    live: u64,
    enabled_live: u64,
    vod: u64,
    enabled_vod: u64,
    series: u64,
    enabled_series: u64,
}

async fn counts(id: i64) -> laravel::Result<Counts> {
    let sources = db::table("merged_playlist_playlist")
        .select(["playlist_id"])
        .filter(col("merged_playlist_id").eq(id));
    let groups = db::table("groups")
        .filter(col("playlist_id").is_in(sources) & col("deleted_at").is_null())
        .count()
        .await?;
    let channels = |vod: bool, enabled: bool| {
        let mut query = db::table("channels")
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("channels.playlist_id")),
            )
            .filter(
                col("merged_playlist_playlist.merged_playlist_id").eq(id)
                    & col("channels.is_aio_failover_clone").eq(false)
                    & col("channels.is_vod").eq(vod)
                    & merged_channel_rules(),
            );
        if enabled {
            query = query.filter(col("channels.enabled").eq(true));
        }
        query.count()
    };
    let series = |enabled: bool| {
        let mut query = db::table("series")
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("series.playlist_id")),
            )
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(id) & merged_series_condition());
        if enabled {
            query = query.filter(col("series.enabled").eq(true));
        }
        query.count()
    };
    Ok(Counts {
        groups,
        live: channels(false, false).await?,
        enabled_live: channels(false, true).await?,
        vod: channels(true, false).await?,
        enabled_vod: channels(true, true).await?,
        series: series(false).await?,
        enabled_series: series(true).await?,
    })
}

fn enabled(count: u64) -> String {
    lang::trans("Enabled: :count", &[("count", &count)])
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // `DateFormatService::format()`: the columns hold the editor's wall clock, read as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let records = OutputMergedPlaylist::query().filter(OutputMergedPlaylist::user_id.eq(user.id));
    let (playlists, sort, pagination) = resource::paginate(records, &query, &["name"], SORTABLE, "id").await?;
    let mut rows = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        let counts = counts(playlist.id).await?;
        rows.push(
            Row::new(playlist.id.to_string())
                .cell("id", playlist.id)
                .cell("name", playlist.name)
                .cell("groups_count", counts.groups)
                .cell("live_channels_count", counts.live)
                .description("live_channels_count", enabled(counts.enabled_live))
                .cell("vod_channels_count", counts.vod)
                .description("vod_channels_count", enabled(counts.enabled_vod))
                .cell("series_count", counts.series)
                .description("series_count", enabled(counts.enabled_series))
                .cell("enable_proxy", playlist.enable_proxy)
                .cell("created_at", formatted(playlist.created_at))
                .cell("updated_at", formatted(playlist.updated_at)),
        );
    }

    let mut columns = vec![
        Column::text("id", "ID").sortable().toggleable(),
        Column::text("name", "Name").sortable(),
        Column::text("groups_count", "Groups").toggleable(),
        Column::text("live_channels_count", "Live").toggleable(),
        Column::text("vod_channels_count", "VOD").toggleable(),
        Column::text("series_count", "Series").toggleable(),
    ];
    if can_use_proxy(&user) {
        columns.push(
            Column::toggle("enable_proxy", "Proxy", "/merged-playlists/{key}/flags")
                .sortable()
                .toggleable()
                .tooltip("Toggle proxy status"),
        );
    }
    columns.extend([
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ]);

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns,
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New merged playlist", "/merged-playlists/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group(
                "menu",
                "Actions",
                vec![
                    Action::link("download_m3u", "Download M3U", "/merged-playlists/{key}/links/m3u")
                        .icon(Icon::Download),
                    Action::link("download_epg", "Download EPG", "/merged-playlists/{key}/links/epg")
                        .icon(Icon::Download),
                    Action::link(
                        "download_epg_gzip",
                        "Download EPG (Gzip)",
                        "/merged-playlists/{key}/links/epg-gzip",
                    )
                    .icon(Icon::Download),
                    Action::link("hdhr", "HDHomeRun URL", "/merged-playlists/{key}/links/hdhr")
                        .icon(Icon::ExternalLink),
                    Action::delete("delete", "Delete", "/merged-playlists/{key}").confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::visit("edit", "Edit", "/merged-playlists/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::visit("view", "View", "/merged-playlists/{key}")
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/merged-playlists").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans("No merged playlists", &[]),
    }
    .offer_every_row_action();
    Ok(Index { table }.render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enable_proxy: Option<bool>,
}

/// The Proxy switch (`ToggleColumn`), the user's only with the proxy.
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let before = combined::find(KIND, &user, id).await?;
    if let Some(value) = input.enable_proxy {
        laravel::abort_if(!can_use_proxy(&user), 403)?;
        let mut after = before.clone();
        after.enable_proxy = value;
        let now = fresh_timestamp().await?;
        combined::save(KIND, &before, &after, &crate::playlist::short_urls::app_url(), now).await?;
    }
    Ok(Redirect::back())
}

/// The merge's M3U, EPG or HDHomeRun URL.
pub async fn link(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    request: Request,
) -> laravel::Result<Redirect> {
    let playlist = combined::find(KIND, &user, id).await?;
    combined::link(KIND, &playlist, &kind, &request).await
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    combined::delete(KIND, &combined::find(KIND, &user, id).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(KIND.path()),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    for playlist in combined::selected(KIND, &user, &input.keys).await? {
        combined::delete(KIND, &playlist).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The merged playlist's view page (`ViewMergedPlaylist`): Edit and its counts.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::find(KIND, &user, id).await?;
    let counts = counts(playlist.id).await?;
    let stats = vec![
        super::view::count("Live Channels", counts.live, Some(counts.enabled_live), Icon::Tv),
        super::view::count("VOD", counts.vod, Some(counts.enabled_vod), Icon::Film),
        super::view::count("Series", counts.series, Some(counts.enabled_series), Icon::Video),
        super::view::count("Groups", counts.groups, None, Icon::Layers),
    ];
    let actions = vec![Action::visit("edit", "Edit", format!("/merged-playlists/{id}/edit")).icon(Icon::Pencil)];
    super::view::render(
        KIND.output(),
        id,
        playlist.name.clone(),
        stats,
        Vec::new(),
        actions,
        &request,
    )
    .await
}
