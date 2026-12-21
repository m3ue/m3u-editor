//! Custom Playlists (`CustomPlaylistResource`): the list, with each playlist's streams and
//! content counts and its Proxy switch, its links, Duplicate and deletes; the create and edit
//! form in `form`, and its custom groups and categories (`GroupsRelationManager`,
//! `CategoriesRelationManager`) in `tags`.

pub(super) mod form;
pub(in crate::http::handlers::ui) mod items;
mod tags;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;

use super::combined::{self, Kind};
use super::sources::can_use_proxy;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{self, Action, Column, Field, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::{OutputCustomPlaylist, User};
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

const KIND: Kind = Kind::Custom;

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    route.get("/custom-playlists", index);
    route.delete("/custom-playlists", destroy_selected);
    route.get("/custom-playlists/create", form::create);
    route.post("/custom-playlists", form::store);
    route.get("/custom-playlists/{record}", show);
    route.get("/custom-playlists/{record}/edit", form::edit);
    route.put("/custom-playlists/{record}", form::update);
    route.delete("/custom-playlists/{record}", destroy);
    route.put("/custom-playlists/{record}/flags", flags);
    route.post("/custom-playlists/{record}/duplicate", duplicate);
    route.get("/custom-playlists/{record}/links/{kind}", link);
    route.post("/custom-playlists/{record}/tags/{kind}", tags::store);
    route.delete("/custom-playlists/{record}/tags/{kind}", tags::destroy_selected);
    route.post("/custom-playlists/{record}/tags/{kind}/reorder", tags::reorder);
    route.put("/custom-playlists/{record}/tags/{kind}/{tag}", tags::rename);
    route.delete("/custom-playlists/{record}/tags/{kind}/{tag}", tags::destroy);
    items::routes(route);
}

/// The custom playlists.
#[derive(Page)]
#[page("custom-playlists/Index")]
pub struct Index {
    table: Table,
}

const SORTABLE: &[&str] = &[
    "id",
    "name",
    "available_streams",
    "enable_proxy",
    "created_at",
    "updated_at",
];

/// The playlist's live channels, VOD and series, each with the enabled ones (`withCount()`).
async fn counts(id: i64) -> laravel::Result<[u64; 6]> {
    let channels = |vod: bool, enabled: bool| {
        let mut query = db::table("channel_custom_playlist")
            .join(
                "channels",
                col("channels.id").eq(col("channel_custom_playlist.channel_id")),
            )
            .filter(
                col("channel_custom_playlist.custom_playlist_id").eq(id)
                    & col("channels.is_aio_failover_clone").eq(false)
                    & col("channels.is_vod").eq(vod),
            );
        if enabled {
            query = query.filter(col("channels.enabled").eq(true));
        }
        query.count()
    };
    let series = |enabled: bool| {
        let mut query = db::table("series_custom_playlist")
            .join("series", col("series.id").eq(col("series_custom_playlist.series_id")))
            .filter(col("series_custom_playlist.custom_playlist_id").eq(id));
        if enabled {
            query = query.filter(col("series.enabled").eq(true));
        }
        query.count()
    };
    Ok([
        channels(false, false).await?,
        channels(false, true).await?,
        channels(true, false).await?,
        channels(true, true).await?,
        series(false).await?,
        series(true).await?,
    ])
}

/// `hasPooledSourcePlaylists()`: a channel comes from a source whose Provider Profiles pool
/// its connections (not redirecting players), which only works through the proxy.
pub(super) async fn has_pooled_sources(id: i64) -> laravel::Result<bool> {
    db::table("channel_custom_playlist")
        .join(
            "channels",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        )
        .join("playlists", col("playlists.id").eq(col("channels.playlist_id")))
        .filter(
            col("channel_custom_playlist.custom_playlist_id").eq(id)
                & col("channels.is_aio_failover_clone").eq(false)
                & col("playlists.profiles_enabled").eq(true)
                & col("playlists.profiles_redirect").eq(false),
        )
        .exists()
        .await
}

/// `M3uProxyService::getPlaylistActiveStreamsCount()`, cached as the Sources list caches it.
async fn active_streams(id: i64, uuid: &str) -> laravel::Result<i64> {
    let uuid = uuid.to_owned();
    laravel::cache::remember(&format!("active_streams_{id}"), 5.seconds(), async move || {
        Ok(crate::proxy::client::playlist_active_streams(&uuid).await)
    })
    .await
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
    let records = OutputCustomPlaylist::query().filter(OutputCustomPlaylist::user_id.eq(user.id));
    let (playlists, sort, pagination) = resource::paginate(records, &query, &["name"], SORTABLE, "id").await?;
    let enabled = |count: u64| lang::trans("Enabled: :count", &[("count", &count)]);
    let mut rows = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        let [live, enabled_live, vod, enabled_vod, series, enabled_series] = counts(playlist.id).await?;
        // `getStateUsing()`: pooled sources need the proxy, so it's switched on (quietly)
        let pooled = has_pooled_sources(playlist.id).await?;
        let mut proxy = playlist.enable_proxy;
        if pooled && !proxy {
            db::table(KIND.table())
                .filter(col("id").eq(playlist.id))
                .update(Values::new().set("enable_proxy", true))
                .await?;
            proxy = true;
        }
        let mut row = Row::new(playlist.id.to_string())
            .cell("id", playlist.id)
            .cell("name", playlist.name)
            .cell(
                "available_streams",
                match playlist.available_streams {
                    0 => "∞".to_owned(),
                    streams => streams.to_string(),
                },
            )
            .description(
                "available_streams",
                lang::trans(
                    "Active: :count",
                    &[("count", &active_streams(playlist.id, &playlist.uuid).await?)],
                ),
            )
            .cell("live_channels_count", live)
            .description("live_channels_count", enabled(enabled_live))
            .cell("vod_channels_count", vod)
            .description("vod_channels_count", enabled(enabled_vod))
            .cell("series_count", series)
            .description("series_count", enabled(enabled_series))
            .cell("enable_proxy", proxy)
            .cell("created_at", formatted(playlist.created_at))
            .cell("updated_at", formatted(playlist.updated_at));
        if pooled {
            row = row
                .disable("enable_proxy")
                .tooltip("enable_proxy", lang::trans("Required (pooled sources)", &[]));
        }
        rows.push(row);
    }

    let mut columns = vec![
        Column::text("id", "ID").sortable().toggleable(),
        Column::text("name", "Name").sortable(),
        Column::text("available_streams", "Streams")
            .sortable()
            .toggleable()
            .tooltip("Total streams available for this playlist (∞ indicates no limit)"),
        Column::text("live_channels_count", "Live").toggleable(),
        Column::text("vod_channels_count", "VOD").toggleable(),
        Column::text("series_count", "Series").toggleable(),
    ];
    if can_use_proxy(&user) {
        columns.push(
            Column::toggle("enable_proxy", "Proxy", "/custom-playlists/{key}/flags")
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
            Action::visit("create", "New custom playlist", "/custom-playlists/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group(
                "menu",
                "Actions",
                vec![
                    Action::link("download_m3u", "Download M3U", "/custom-playlists/{key}/links/m3u")
                        .icon(Icon::Download),
                    Action::link("download_epg", "Download EPG", "/custom-playlists/{key}/links/epg")
                        .icon(Icon::Download),
                    Action::link(
                        "download_epg_gzip",
                        "Download EPG (Gzip)",
                        "/custom-playlists/{key}/links/epg-gzip",
                    )
                    .icon(Icon::Download),
                    Action::link("hdhr", "HDHomeRun URL", "/custom-playlists/{key}/links/hdhr")
                        .icon(Icon::ExternalLink),
                    Action::post("duplicate", "Duplicate", "/custom-playlists/{key}/duplicate")
                        .icon(Icon::Copy)
                        .confirm(
                            "Duplicate",
                            Some("Duplicate custom playlist now?"),
                            "Yes, duplicate now",
                        )
                        .field(
                            Field::text("name", "Playlist name")
                                .help("This will be the name of the duplicated playlist."),
                        )
                        .rules_from::<DuplicateForm>(),
                    Action::delete("delete", "Delete", "/custom-playlists/{key}").confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::visit("edit", "Edit", "/custom-playlists/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::visit("view", "View", "/custom-playlists/{key}")
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/custom-playlists").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans("No custom playlists", &[]),
    }
    .offer_every_row_action();
    Ok(Index { table }.render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enable_proxy: Option<bool>,
}

/// The Proxy switch (`ToggleColumn`), the user's only with the proxy, and held on while the
/// playlist has pooled sources (`beforeStateUpdated()`).
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let before = combined::find(KIND, &user, id).await?;
    if let Some(value) = input.enable_proxy {
        laravel::abort_if(!can_use_proxy(&user), 403)?;
        let mut after = before.clone();
        after.enable_proxy = value || has_pooled_sources(id).await?;
        let now = fresh_timestamp().await?;
        combined::save(KIND, &before, &after, &crate::playlist::short_urls::app_url(), now).await?;
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authenticated)]
pub struct DuplicateForm {
    #[validate(required, max_length(255), label = "Playlist name")]
    name: String,
}

/// "Duplicate" (`DuplicateCustomPlaylist::run()`), queued.
pub async fn duplicate(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<DuplicateForm>,
) -> laravel::Result<Redirect> {
    let playlist = combined::find(KIND, &user, id).await?;
    crate::jobs::DuplicateCustomPlaylist {
        options: crate::custom_playlist::duplicate::Options {
            custom_playlist_id: playlist.id,
            name: Some(input.name),
        },
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Custom playlist is being duplicated",
        Some(&lang::trans(
            "The custom playlist is being duplicated in the background. You will be notified on completion.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// The playlist's M3U, EPG or HDHomeRun URL.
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

/// The custom playlist's view page (`ViewCustomPlaylist`): Edit and its counts.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::find(KIND, &user, id).await?;
    let [live, enabled_live, vod, enabled_vod, series, enabled_series] = counts(playlist.id).await?;
    let stats = vec![
        super::view::count("Live Channels", live, Some(enabled_live), Icon::Tv),
        super::view::count("VOD", vod, Some(enabled_vod), Icon::Film),
        super::view::count("Series", series, Some(enabled_series), Icon::Video),
    ];
    let actions = vec![Action::visit("edit", "Edit", format!("/custom-playlists/{id}/edit")).icon(Icon::Pencil)];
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
