//! Playlist Aliases (`PlaylistAliasResource`): the list, with each alias's target, bouquets,
//! streams and content counts and its Proxy switch, its links, Duplicate and deletes; the
//! create and edit form in `form`, and its Channel Filter tab (the group and category pickers,
//! the bouquets and the live group order) in `filter`. Bouquets, the reusable group selections
//! the aliases allow or block, are in `bouquets`.

mod bouquets;
mod filter;
pub(crate) mod form;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use super::sources::can_use_proxy;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{self, Action, Column, Field, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::{OutputPlaylistAlias, User};
use crate::playlist::output::{self as output, Kind as OutputKind};
use crate::playlist::short_urls;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_date_format};

const PATH: &str = "/aliases";
const TABLE: &str = "playlist_aliases";
/// The morph alias (`Relation::morphMap()`).
const MORPH: &str = "alias";

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    bouquets::routes(route);
    route.get("/aliases", index);
    route.delete("/aliases", destroy_selected);
    route.get("/aliases/create", form::create);
    route.post("/aliases", form::store);
    route.post("/aliases/provider-urls", form::provider_urls);
    route.get("/aliases/{record}", show);
    route.get("/aliases/{record}/edit", form::edit);
    route.put("/aliases/{record}", form::update);
    route.delete("/aliases/{record}", destroy);
    route.put("/aliases/{record}/flags", flags);
    route.post("/aliases/{record}/duplicate", duplicate);
    route.post("/aliases/{record}/test-xtream", form::test_xtream);
    route.get("/aliases/{record}/links/{kind}", link);
    route.post("/aliases/{record}/filter/{kind}", filter::picker_rows);
    route.post("/aliases/{record}/bouquets", filter::create_bouquet);
}

/// A `playlist_aliases` row: the columns the pages read and save.
#[derive(db::FromRow, Clone, Debug, PartialEq)]
pub(crate) struct AliasRow {
    pub id: i64,
    pub user_id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub name: String,
    pub uuid: String,
    pub description: Option<String>,
    pub user_agent: String,
    pub xtream_config: Option<Value>,
    pub inherit_dns_failover: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    pub expires_at: Option<Timestamp>,
    pub group_filter: Option<Value>,
    pub hdhr_enabled: bool,
    pub m3u_enabled: bool,
    pub xapi_enabled: bool,
    pub xmltv_enabled: bool,
    pub m3u_url_template: Option<String>,
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    pub streams: i32,
    pub available_streams: i32,
    pub strict_live_ts: Option<bool>,
    pub use_sticky_session: Option<bool>,
    pub stream_profile_id: Option<i64>,
    pub vod_stream_profile_id: Option<i64>,
    pub custom_headers: Option<Value>,
    pub short_urls_enabled: bool,
    pub short_urls: Option<Value>,
    pub default_auth_mode: String,
    pub default_auth_password: Option<String>,
    pub internal_auth_secret: Option<String>,
    pub xtream_status: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The alias's view page (the panel's View slide-over): its links, Xtream API login and guide.
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let alias = find(&user, id).await?;
    let actions = vec![Action::visit("edit", "Edit", format!("/aliases/{id}/edit")).icon(Icon::Pencil)];
    super::view::render(
        OutputKind::Alias,
        id,
        alias.name,
        Vec::new(),
        Vec::new(),
        actions,
        &request,
    )
    .await
}

/// The user's alias, else a 404.
pub(crate) async fn find(user: &User, id: i64) -> laravel::Result<AliasRow> {
    db::table(TABLE)
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .first::<AliasRow>()
        .await?
        .or_abort(404)
}

/// The record a form route names: the user's alias, or an unsaved one (`create`).
pub(super) async fn find_or_new(user: &User, record: &str) -> laravel::Result<AliasRow> {
    match record {
        "create" => Ok(form::blank(user)),
        id => find(user, id.parse().ok().or_abort(404)?).await,
    }
}

/// What the alias points at (`getEffectivePlaylist()`): its playlist, custom playlist or
/// merged playlist, with its name, label and edit page.
pub(super) struct Target {
    pub name: String,
    pub kind: &'static str,
    pub url: String,
}

async fn target(alias: &AliasRow) -> laravel::Result<Option<Target>> {
    let found = |table: &'static str, id: Option<i64>| async move {
        match id {
            Some(id) => db::table(table).filter(col("id").eq(id)).value::<String>("name").await,
            None => Ok(None),
        }
    };
    if let Some(name) = found("playlists", alias.playlist_id).await? {
        return Ok(Some(Target {
            name,
            kind: "Playlist",
            url: format!("/playlists/{}/edit", alias.playlist_id.unwrap_or_default()),
        }));
    }
    if let Some(name) = found("custom_playlists", alias.custom_playlist_id).await? {
        return Ok(Some(Target {
            name,
            kind: "Custom Playlist",
            url: format!(
                "/custom-playlists/{}/edit",
                alias.custom_playlist_id.unwrap_or_default()
            ),
        }));
    }
    Ok(found("merged_playlists", alias.merged_playlist_id)
        .await?
        .map(|name| Target {
            name,
            kind: "Merged Playlist",
            url: format!(
                "/merged-playlists/{}/edit",
                alias.merged_playlist_id.unwrap_or_default()
            ),
        }))
}

/// The page.
#[derive(Page)]
#[page("aliases/Index")]
pub struct Index {
    table: Table,
}

const SORTABLE: &[&str] = &["id", "enable_proxy", "created_at", "updated_at"];

/// The alias's enabled live channels, VOD and series (`enabled_live_channels()`,
/// `enabled_vod_channels()`, `enabled_series()`), through its filters.
async fn enabled_counts(id: i64) -> laravel::Result<[u64; 3]> {
    use crate::playlist::output::channels::{Vod, scope};
    let Some(playlist) = output::find(OutputKind::Alias, id).await? else {
        return Ok([0; 3]);
    };
    if playlist.alias.as_ref().is_none_or(|alias| {
        alias.playlist_id.is_none() && alias.custom_playlist_id.is_none() && alias.merged_playlist_id.is_none()
    }) {
        return Ok([0; 3]);
    }
    Ok([
        scope(&playlist, Vod::None).await?.count().await?,
        scope(&playlist, Vod::Only).await?.count().await?,
        crate::playlist::output::series::scope(&playlist).await?.count().await?,
    ])
}

/// `M3uProxyService::getPlaylistActiveStreamsCount()`, cached for 5 seconds.
async fn active_streams(id: i64, uuid: &str) -> laravel::Result<i64> {
    let uuid = uuid.to_owned();
    laravel::cache::remember(&format!("alias_active_streams_{id}"), 5.seconds(), async move || {
        Ok(crate::proxy::client::playlist_active_streams(&uuid).await)
    })
    .await
}

/// The alias's bouquets, by name, in the order they were assigned.
pub(super) async fn bouquet_names(id: i64) -> laravel::Result<Vec<String>> {
    db::table("bouquet_playlist_alias")
        .join(
            "bouquets",
            col("bouquets.id").eq(col("bouquet_playlist_alias.bouquet_id")),
        )
        .filter(col("bouquet_playlist_alias.playlist_alias_id").eq(id))
        .order_by(col("bouquet_playlist_alias.id").asc())
        .pluck("bouquets.name")
        .await
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let timezone = settings.timezone();
    // `DateFormatService::format()`: the columns hold the editor's wall clock, read as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let records = OutputPlaylistAlias::query().filter(OutputPlaylistAlias::user_id.eq(user.id));
    let (aliases, sort, pagination) = resource::paginate(records, &query, &["id", "name"], SORTABLE, "id").await?;
    let ids: Vec<i64> = aliases.iter().map(|alias| alias.id).collect();
    let rows_by_id: std::collections::HashMap<i64, AliasRow> = db::table(TABLE)
        .filter(col("id").is_in(ids))
        .get::<AliasRow>()
        .await?
        .into_iter()
        .map(|alias| (alias.id, alias))
        .collect();
    let enabled = |count: u64| lang::trans("Enabled: :count", &[("count", &count)]);
    let mut rows = Vec::with_capacity(aliases.len());
    for alias in aliases {
        let Some(alias) = rows_by_id.get(&alias.id) else {
            continue;
        };
        let [live, vod, series] = enabled_counts(alias.id).await?;
        let target = target(alias).await?;
        let alias_of = match &target {
            Some(target) => format!("{} ({})", target.name, target.kind),
            None => "N/A".to_owned(),
        };
        let user_info = alias
            .xtream_status
            .as_ref()
            .and_then(|status| status.get("user_info"))
            .filter(|info| crate::support::json::truthy(info));
        let text = |value: Option<&Value>| value.map(crate::support::json::to_string);
        let expires = user_info
            .and_then(|info| info.get("exp_date"))
            .filter(|value| crate::support::json::truthy(value))
            .and_then(|value| Timestamp::from_second(crate::support::json::int(value)).ok())
            // Carbon's `toDayDateTimeString()`
            .map(|at| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "D, M j, Y g:i A"));
        let mut row = Row::new(alias.id.to_string());
        // The column's link (`->url()`), which a cell can't carry
        match &target {
            Some(target) => row = row.url("source_playlist", target.url.clone()),
            None => row = row.disable("source_playlist"),
        }
        rows.push(
            row.cell("id", alias.id)
                .cell("name", alias.name.clone())
                .description("name", alias.description.clone().unwrap_or_default())
                .cell("alias_of", alias_of)
                .cell("bouquets", bouquet_names(alias.id).await?)
                .cell(
                    "user_info",
                    text(user_info.and_then(|info| info.get("max_connections"))).unwrap_or_else(|| "N/A".to_owned()),
                )
                .description(
                    "user_info",
                    format!(
                        "Active: {}",
                        text(user_info.and_then(|info| info.get("active_cons"))).unwrap_or_else(|| "0".to_owned())
                    ),
                )
                .cell(
                    "available_streams",
                    match alias.available_streams {
                        0 => "∞".to_owned(),
                        streams => streams.to_string(),
                    },
                )
                .description(
                    "available_streams",
                    format!("Active: {}", active_streams(alias.id, &alias.uuid).await?),
                )
                .cell("live_count", Value::Null)
                .description("live_count", enabled(live))
                .cell("vod_count", Value::Null)
                .description("vod_count", enabled(vod))
                .cell("series_count", Value::Null)
                .description("series_count", enabled(series))
                .cell("enable_proxy", alias.enable_proxy)
                .cell("exp_date", expires.unwrap_or_else(|| "N/A".to_owned()))
                .cell("created_at", formatted(alias.created_at))
                .cell("updated_at", formatted(alias.updated_at))
                .value("name", format!("{} (Copy)", alias.name)),
        );
    }

    let mut columns = vec![
        Column::text("id", "ID").sortable().toggleable(),
        Column::text("name", "Name"),
        Column::text("alias_of", "Alias of"),
        Column::badge("bouquets", "Bouquets").toggleable(),
        Column::text("user_info", "Provider Streams").toggleable().hidden(),
        Column::text("available_streams", "Proxy Streams")
            .toggleable()
            .tooltip("Total streams available for this playlist (∞ indicates no limit)"),
        Column::text("live_count", "Live").toggleable(),
        Column::text("vod_count", "VOD").toggleable(),
        Column::text("series_count", "Series").toggleable(),
    ];
    if can_use_proxy(&user) {
        columns.push(
            Column::toggle("enable_proxy", "Proxy", "/aliases/{key}/flags")
                .sortable()
                .toggleable()
                .tooltip("Toggle proxy status"),
        );
    }
    columns.extend([
        Column::text("exp_date", "Expiry Date").toggleable().hidden(),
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
            Action::visit("create", "New playlist alias", "/aliases/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group(
                "menu",
                "Actions",
                vec![
                    Action::visit("source_playlist", "Open source playlist", "/aliases/{key}/edit").icon(Icon::Link),
                    Action::link("download_m3u", "Download M3U", "/aliases/{key}/links/m3u").icon(Icon::Download),
                    Action::link("download_epg", "Download EPG", "/aliases/{key}/links/epg").icon(Icon::Download),
                    Action::link(
                        "download_epg_gzip",
                        "Download EPG (Gzip)",
                        "/aliases/{key}/links/epg-gzip",
                    )
                    .icon(Icon::Download),
                    Action::link("hdhr", "HDHomeRun URL", "/aliases/{key}/links/hdhr").icon(Icon::ExternalLink),
                    Action::post("duplicate", "Duplicate", "/aliases/{key}/duplicate")
                        .icon(Icon::Copy)
                        .confirm("Duplicate", Some("Duplicate this alias now?"), "Yes, duplicate now")
                        .field(
                            Field::text("name", "Alias name")
                                .required()
                                .help("This will be the name of the duplicated alias."),
                        ),
                    Action::delete("delete", "Delete", "/aliases/{key}").confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::visit("view", "View", "/aliases/{key}")
                .icon(Icon::Eye)
                .icon_only(),
            Action::visit("edit", "Edit", "/aliases/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/aliases").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans("No playlist aliases", &[]),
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
    let alias = find(&user, id).await?;
    if let Some(value) = input.enable_proxy {
        laravel::abort_if(!can_use_proxy(&user), 403)?;
        if value != alias.enable_proxy {
            db::table(TABLE)
                .filter(col("id").eq(alias.id))
                .update(
                    Values::new()
                        .set("enable_proxy", value)
                        .set("updated_at", fresh_timestamp().await?),
                )
                .await?;
        }
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authenticated)]
pub struct DuplicateForm {
    #[validate(required, max_length(255), label = "Alias name")]
    name: String,
}

/// "Duplicate": a copy without the identifier, login and status, with a new ordered UUID and
/// the same bouquets (it keeps the same target, so each still applies).
pub async fn duplicate(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<DuplicateForm>,
) -> laravel::Result<Redirect> {
    let alias = find(&user, id).await?;
    let now = fresh_timestamp().await?;
    let mut copy = alias.clone();
    copy.name = input.name;
    copy.username = None;
    copy.password = None;
    copy.expires_at = None;
    copy.xtream_status = None;
    db::transaction(async |_| {
        let new_id = form::insert(&copy, now).await?;
        let bouquets: Vec<i64> = db::table("bouquet_playlist_alias")
            .filter(col("playlist_alias_id").eq(alias.id))
            .order_by(col("id").asc())
            .pluck("bouquet_id")
            .await?;
        for bouquet in bouquets {
            db::table("bouquet_playlist_alias")
                .insert(
                    Values::new()
                        .set("bouquet_id", bouquet)
                        .set("playlist_alias_id", new_id),
                )
                .await?;
        }
        Ok(())
    })
    .await?;
    toast(
        "success",
        "Alias duplicated",
        Some(&format!("\"{}\" has been duplicated successfully.", alias.name)),
    )?;
    Ok(Redirect::back())
}

/// The alias's M3U, EPG (plain or gzipped) or HDHomeRun URL (`PlaylistFacade::getUrls()`).
pub async fn link(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    request: Request,
) -> laravel::Result<Redirect> {
    let alias = find(&user, id).await?;
    let output = output::find(OutputKind::Alias, alias.id).await?.or_abort(404)?;
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    let root = crate::http::base_url::root_url(&request);
    let urls = crate::playlist::output::urls::urls(&output, &root, now)
        .await?
        .or_abort(404)?;
    let url = match kind.as_str() {
        "m3u" => urls.m3u,
        "epg" => urls.epg,
        "epg-gzip" => Some(urls.epg_zip),
        "hdhr" => urls.hdhr,
        _ => None,
    };
    Ok(Redirect::to(url.or_abort(404)?))
}

/// `$record->delete()`: the `deleting` hook (its short URLs and viewers), then the row, whose
/// foreign keys cascade, and the cached guide it leaves behind.
async fn delete(alias: &AliasRow) -> laravel::Result<()> {
    short_urls::remove(&alias.uuid).await?;
    db::table("playlist_viewers")
        .filter(col("viewerable_type").eq(MORPH) & col("viewerable_id").eq(alias.id))
        .delete()
        .await?;
    db::table(TABLE).filter(col("id").eq(alias.id)).delete().await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[(TABLE, &[alias.id])]).await
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    delete(&find(&user, id).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let aliases = db::table(TABLE)
        .filter(col("id").is_in(ids) & col("user_id").eq(user.id))
        .get::<AliasRow>()
        .await?;
    for alias in aliases {
        delete(&alias).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
