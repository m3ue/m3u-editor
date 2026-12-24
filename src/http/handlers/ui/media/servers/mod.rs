//! Media Servers (`MediaServerIntegrationResource`): the user's Emby, Jellyfin and Plex servers,
//! local media and WebDAV libraries and AIOStreams addons, with their sync progress and
//! counts, the Enabled switch, and the actions that sync, reset, flush, clean up and delete them.
//! The create and edit form is in `form`, its Plex Management and Networks tabs in `plex`.

pub(crate) mod aio;
pub(in crate::http::handlers::ui) mod browse;
pub(super) mod emby;
pub(super) mod form;
pub(super) mod plex;

use laravel::auth::Authenticated;
use laravel::db::{self, Values};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Row, Table, TableFilter, TableQuery, Tone, Variant, toast,
};
use crate::media::{self, server_actions};
use crate::models::{Channel, MediaServerIntegration, Playlist, Series, User};
use crate::support::{app_time, php_url};
use laravel::lang;

const PATH: &str = "/media-server-integrations";

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name"];

/// The columns that sort by their own value.
const SORTABLE: &[&str] = &["name", "status", "last_synced_at"];

/// The count columns, which sort by a count of the playlist's rows.
const COUNTED: &[&str] = &["channels_count", "series_count"];

/// The media servers.
#[derive(Page)]
#[page("media-server-integrations/Index")]
pub struct Index {
    subheading: String,
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ServerQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "type")]
    kind: Option<String>,
    enabled: Option<String>,
}

impl ServerQuery {
    fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// `typeOptions()`: AIOStreams only while it's enabled.
pub(super) fn type_options() -> Vec<(&'static str, String)> {
    let mut options = vec![
        ("emby", "Emby".to_owned()),
        ("jellyfin", lang::get!("Jellyfin (and compatible APIs)")),
        ("plex", "Plex".to_owned()),
        ("local", "Local Media".to_owned()),
        ("webdav", "WebDAV".to_owned()),
    ];
    if crate::config::aiostreams_enabled() {
        options.push(("aiostreams", "AIOStreams".to_owned()));
    }
    options
}

/// The user's media servers (`getEloquentQuery()`), less AIOStreams while it's off.
pub(super) fn owned(user: &User) -> db::Builder<MediaServerIntegration> {
    let records = MediaServerIntegration::query().filter(MediaServerIntegration::user_id.eq(user.id));
    if crate::config::aiostreams_enabled() {
        records
    } else {
        records.filter(MediaServerIntegration::kind.ne("aiostreams"))
    }
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<MediaServerIntegration> {
    owned(user)
        .filter(MediaServerIntegration::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<ServerQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let options = type_options();
    let type_filter = TableFilter::new(
        "type",
        "Type",
        options.iter().map(|(value, label)| Choice::new(value, label)).collect(),
        query.kind.clone(),
    );
    let enabled_filter = TableFilter::new(
        "enabled",
        "Enabled",
        vec![Choice::new("1", "Yes"), Choice::new("0", "No")],
        query.enabled.clone(),
    );

    let mut records = owned(&user);
    if let Some(kind) = type_filter.value.as_deref() {
        records = records.filter(MediaServerIntegration::kind.eq(kind.to_owned()));
    }
    match enabled_filter.value.as_deref() {
        Some("1") => records = records.filter(MediaServerIntegration::enabled.eq(true)),
        Some("0") => records = records.filter(MediaServerIntegration::enabled.eq(false)),
        _ => {}
    }
    let mut page_query = query.table();
    let sortable = [SORTABLE, COUNTED].concat();
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref().filter(|sort| COUNTED.contains(&sort.column.as_str())) {
        // A count of another table's rows by the playlist, which no relationship names
        let count = if sort.column == "channels_count" {
            db::raw!(
                "(SELECT count(*) FROM channels WHERE channels.playlist_id = media_server_integrations.playlist_id)"
            )
        } else {
            db::raw!("(SELECT count(*) FROM series WHERE series.playlist_id = media_server_integrations.playlist_id)")
        };
        records = records.order_by(match sort.direction {
            resource::Direction::Asc => count.asc(),
            resource::Direction::Desc => count.desc(),
        });
        page_query.sort = None;
    }
    let (servers, plain_sort, pagination) =
        resource::paginate(records, &page_query, SEARCHABLE, SORTABLE, "id").await?;

    let timezone = app_time::timezone(Some(
        &crate::support::settings::GeneralSettings::load().await?.timezone_name(),
    ));
    let now = Timestamp::now();
    let mut rows = Vec::with_capacity(servers.len());
    for server in &servers {
        rows.push(row(server, &options, now, &timezone).await?);
    }
    // Every Libraries badge is green (`->color('success')`)
    let library_names: Vec<String> = servers.iter().map(libraries).collect();
    let syncing = owned(&user)
        .filter(MediaServerIntegration::status.eq("processing"))
        .exists()
        .await?;

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: columns(&library_names),
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort: sort.or(plain_sort),
        pagination,
        header_actions: vec![
            Action::visit("create", "Add Media Server", format!("{PATH}/create"))
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group("actions", "Actions", row_menu()).icon_only(),
            Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::post("sync", "Sync Selected", format!("{PATH}/sync"))
                .icon(Icon::RefreshCw)
                .confirm(
                    "Sync Selected",
                    Some("Are you sure you would like to do this?"),
                    "Confirm",
                ),
            Action::post("reset", "Reset status", format!("{PATH}/reset"))
                .icon(Icon::Undo2)
                .confirm(
                    "Reset status",
                    Some("Reset status for the selected media servers so they can be synced again."),
                    "Yes, reset now",
                ),
            Action::delete("delete", "Delete selected", PATH).confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        empty: "No media servers".to_owned(),
        record_action: Some("edit".to_owned()),
        poll: Some(if syncing { 3 } else { 10 }),
        select_all: None,
        filters: vec![type_filter, enabled_filter],
    };
    Ok(Index {
        subheading: lang::get!(
            "Connect media servers (Emby, Jellyfin, Plex), local media libraries, and WebDAV shares."
        ),
        table,
    }
    .render())
}

fn columns(library_names: &[String]) -> Vec<Column> {
    let library_colors: Vec<(&str, Tone)> = library_names
        .iter()
        .map(|name| (name.as_str(), Tone::Success))
        .collect();
    vec![
        Column::text("name", "Name").sortable(),
        Column::toggle("enabled", "Enabled", format!("{PATH}/{{key}}/flags")),
        Column::badge("type", "Type").colors(&[
            ("Emby", Tone::Success),
            ("Jellyfin (and compatible APIs)", Tone::Info),
            ("Plex", Tone::Warning),
            ("WebDAV", Tone::Primary),
        ]),
        Column::text("host", "Server").toggleable(),
        Column::badge("libraries", "Libraries")
            .toggleable()
            .colors(&library_colors),
        Column::badge("status", "Status").sortable().colors(&[
            ("Processing", Tone::Warning),
            ("Completed", Tone::Success),
            ("Failed", Tone::Danger),
        ]),
        Column::text("channels_count", "Movies").sortable().toggleable(),
        Column::text("series_count", "Series").sortable().toggleable(),
        Column::progress("movie_progress", "Movie Sync").toggleable(),
        Column::progress("series_progress", "Series Sync").toggleable(),
        Column::text("last_synced_at", "Last Synced").sortable(),
    ]
}

/// The Server column: the local filesystem, AIOStreams' manifest origin, or host and port.
fn server_address(server: &MediaServerIntegration) -> String {
    if server.kind == "local" {
        return "Local filesystem".to_owned();
    }
    if server.kind == "aiostreams" {
        let Some(manifest) = server.manifest_url.as_deref().filter(|url| !url.is_empty()) else {
            return "Not configured".to_owned();
        };
        let parts = php_url::parts(manifest);
        let scheme = parts.scheme.as_deref().unwrap_or("https");
        let host = parts.host.as_deref().unwrap_or_default();
        let port = parts.port.map(|port| format!(":{port}")).unwrap_or_default();
        return format!("{scheme}://{host}{port}");
    }
    format!("{}:{}", server.host.as_deref().unwrap_or_default(), server.port)
}

/// The Libraries column: AIOStreams' catalogs picked, else the picked library's name.
fn libraries(server: &MediaServerIntegration) -> String {
    let list = |value: &Option<db::Json<Value>>| -> Vec<Value> {
        value
            .as_ref()
            .and_then(|json| json.0.as_array().cloned())
            .unwrap_or_default()
    };
    if server.kind == "aiostreams" {
        let catalogs = list(&server.aiostreams_catalogs);
        if catalogs.is_empty() {
            return "Not configured".to_owned();
        }
        let selected = if server.aiostreams_enable_all_catalogs {
            catalogs.len()
        } else {
            list(&server.aiostreams_selected_catalog_ids).len()
        };
        return format!("{selected} of {} catalogs", catalogs.len());
    }
    let available = list(&server.available_libraries);
    if available.is_empty() {
        return "Not configured".to_owned();
    }
    let selected = server.selected_library_ids.as_ref().map(|json| &json.0);
    let selected_id = match selected {
        Some(Value::Array(ids)) => ids.first().map(scalar).unwrap_or_default(),
        Some(other) => scalar(other),
        None => String::new(),
    };
    available
        .iter()
        .find(|library| library.get("id").map(scalar).as_deref() == Some(selected_id.as_str()))
        .and_then(|library| library.get("name").map(scalar))
        .unwrap_or_else(|| "N/A".to_owned())
}

/// A JSON scalar as PHP's string cast.
pub(super) fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        _ => String::new(),
    }
}

/// `ucfirst($state)`.
fn ucfirst(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

async fn row(
    server: &MediaServerIntegration,
    options: &[(&str, String)],
    now: Timestamp,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<Row> {
    let (movies, active_movies, series, active_series) = match server.playlist_id {
        Some(playlist) => (
            Channel::query()
                .filter(Channel::playlist_id.eq(playlist))
                .count()
                .await?,
            Channel::query()
                .filter(Channel::playlist_id.eq(playlist) & Channel::enabled.eq(true))
                .count()
                .await?,
            Series::query().filter(Series::playlist_id.eq(playlist)).count().await?,
            Series::query()
                .filter(Series::playlist_id.eq(playlist) & Series::enabled.eq(true))
                .count()
                .await?,
        ),
        None => (0, 0, 0, 0),
    };
    let kind = options
        .iter()
        .find(|(value, _)| *value == server.kind)
        .map_or_else(|| ucfirst(&server.kind), |(_, label)| label.clone());
    let mut row = Row::new(server.id.to_string())
        .cell("name", server.name.clone())
        .cell("enabled", server.enabled)
        .cell("type", kind)
        .cell("host", server_address(server))
        .cell("libraries", libraries(server))
        .cell("status", ucfirst(&server.status))
        .cell("channels_count", movies)
        .description("channels_count", format!("Active: {active_movies}"))
        .cell("series_count", series)
        .description("series_count", format!("Active: {active_series}"))
        .cell("movie_progress", server.movie_progress)
        .cell("series_progress", server.series_progress)
        .cell(
            "last_synced_at",
            server.last_synced_at.map(|at| since(at, now, timezone)),
        );
    if let Some(playlist) = server.playlist_id
        && let Some(playlist) = Playlist::query().find(playlist).await?
    {
        row = row.description("name", format!("Playlist: {}", playlist.name));
    }

    let aiostreams = server.kind == "aiostreams";
    row = row.actions(&header_offered(server));
    if let Some(playlist) = server.playlist_id {
        row = row.url("view_playlist", format!("/playlists/{playlist}"));
    }
    if server.status == "processing" {
        row = row.disable("sync");
    }
    if aiostreams {
        row = row.action(sync_action(
            "This will re-fetch the AIOStreams manifest and update the available catalogs.",
        ));
    }
    Ok(row)
}

/// The row actions a server offers.
pub(super) fn header_offered(server: &MediaServerIntegration) -> Vec<&'static str> {
    let mut offered = vec!["sync", "test", "refresh_libraries"];
    if server.playlist_id.is_some() {
        offered.push("view_playlist");
    }
    if server.kind == "aiostreams" && server.enabled {
        offered.push("browse");
    }
    if server.playlist_id.is_some() {
        offered.extend(["cleanup_duplicates", "flush"]);
    }
    offered.extend(["reset", "delete", "edit"]);
    offered
}

/// "Sync Now".
fn sync_action(description: &str) -> Action {
    Action::post("sync", "Sync Now", format!("{PATH}/{{key}}/sync"))
        .icon(Icon::RefreshCw)
        .confirm("Sync Media Server", Some(description), "Confirm")
}

/// The row's menu (`recordActions()`'s `ActionGroup`).
pub(super) fn row_menu() -> Vec<Action> {
    let one = format!("{PATH}/{{key}}");
    vec![
        sync_action("This will sync all content from the media server. For large libraries, this may take several minutes."),
        Action::post("test", "Test Connection", format!("{one}/test")).icon(Icon::Signal),
        Action::post("refresh_libraries", "Refresh Libraries", format!("{one}/refresh-libraries"))
            .icon(Icon::RefreshCw),
        Action::visit("view_playlist", "View Playlist", "/playlists/{key}").icon(Icon::Eye),
        Action::visit("browse", "Browse Catalog", format!("{one}/browse")).icon(Icon::Play),
        Action::post("cleanup_duplicates", "Cleanup Duplicates", format!("{one}/cleanup-duplicates"))
            .icon(Icon::Trash2)
            .confirm(
                "Cleanup Duplicate Series",
                Some("This will find and merge duplicate series entries that were created due to sync format changes. Duplicate series without episodes will be removed, and their seasons will be merged into the series that has episodes."),
                "Confirm",
            ),
        Action::post("flush", "Flush Library", format!("{one}/flush"))
            .icon(Icon::Trash2)
            .variant(Variant::Destructive)
            .confirm(
                "Flush Library",
                Some("This will permanently delete ALL movies, series, episodes, seasons, and categories from this integration's playlist, then start a fresh sync. This cannot be undone."),
                "Yes, flush and re-sync",
            ),
        Action::post("reset", "Reset status", format!("{one}/reset"))
            .icon(Icon::Undo2)
            .confirm(
                "Reset status",
                Some("Reset media server status so it can be synced again. Only perform this action if you are having problems with the media server syncing."),
                "Yes, reset now",
            ),
        Action::delete("delete", "Delete", one.clone()).confirm(
            "Delete",
            Some("Are you sure you would like to do this?"),
            "Delete",
        ),
    ]
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

/// The Enabled switch (`ToggleColumn`).
pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    if let Some(enabled) = input.enabled
        && enabled != server.enabled
    {
        MediaServerIntegration::query()
            .filter(MediaServerIntegration::id.eq(server.id))
            .update_values(
                Values::new()
                    .set("enabled", enabled)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(Redirect::back())
}

/// The user's selected media servers.
async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<MediaServerIntegration>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user)
        .filter(MediaServerIntegration::id.is_in(ids))
        .order_by(MediaServerIntegration::id.asc())
        .get()
        .await
}

/// "Sync Now".
pub async fn sync(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    server_actions::sync(&server, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Sync Started",
        Some(&format!(
            "Syncing content from {}. You'll be notified when complete.",
            server.name
        )),
    )?;
    Ok(Redirect::back())
}

/// "Sync Selected".
pub async fn sync_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let servers = selected(&user, &input.keys).await?;
    let now = fresh_timestamp().await?;
    for server in &servers {
        server_actions::sync(server, now).await?;
    }
    toast(
        "success",
        "Sync Started",
        Some(&format!("Syncing {} media servers.", servers.len())),
    )?;
    Ok(Redirect::back())
}

/// "Reset status".
pub async fn reset(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    server_actions::reset(&server, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Media server status reset",
        Some("Media server status has been reset."),
    )?;
    Ok(Redirect::back())
}

/// "Reset status" on the selection.
pub async fn reset_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    let now = fresh_timestamp().await?;
    for server in selected(&user, &input.keys).await? {
        server_actions::reset(&server, now).await?;
    }
    toast(
        "success",
        "Media server status reset",
        Some("Status has been reset for the selected media servers."),
    )?;
    Ok(Redirect::back())
}

/// The editor's timezone, which the sync's client stamps with.
pub(super) async fn timezone() -> laravel::Result<laravel::time::tz::TimeZone> {
    Ok(app_time::timezone(Some(
        &crate::support::settings::GeneralSettings::load().await?.timezone_name(),
    )))
}

/// Writes the libraries (and the selection), touching `updated_at` when they change.
async fn save_libraries(
    server: &MediaServerIntegration,
    libraries: &[Value],
    selected: Option<Vec<Value>>,
) -> laravel::Result<()> {
    let libraries = Value::Array(libraries.to_vec());
    let mut values = Values::new();
    let mut dirty = false;
    if server.available_libraries.as_ref().map(|json| &json.0) != Some(&libraries) {
        values = values.set("available_libraries", libraries);
        dirty = true;
    }
    if let Some(selected) = selected.map(Value::Array)
        && server.selected_library_ids.as_ref().map(|json| &json.0) != Some(&selected)
    {
        values = values.set("selected_library_ids", selected);
        dirty = true;
    }
    if dirty {
        MediaServerIntegration::query()
            .filter(MediaServerIntegration::id.eq(server.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(())
}

/// "Test Connection": a connected server's libraries are stored too.
pub async fn test(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    let timezone = timezone().await?;
    let result = media::server_sync::test_connection(server.id, &timezone).await?;
    if !result.success {
        toast("error", "Connection Failed", Some(&result.message))?;
        return Ok(Redirect::back());
    }
    // The connection test may have stored AIOStreams' catalogs, which its libraries are
    let server = find(&user, id).await?;
    let libraries = media::server_sync::fetch_libraries(server.id, &timezone).await?;
    // AIOStreams names no server; its message names the addon (PHP's action fails on it)
    let connected = match (&result.server_name, &result.version) {
        (Some(name), Some(version)) => format!("Connected to {name} (v{version})."),
        _ => result.message.clone(),
    };
    let body = if libraries.is_empty() {
        format!("{connected} No movie or TV show libraries found.")
    } else {
        save_libraries(&server, &libraries, None).await?;
        format!(
            "{connected} Found {} libraries. Edit the integration to select which libraries to import.",
            libraries.len()
        )
    };
    toast("success", "Connection Successful", Some(&body))?;
    Ok(Redirect::back())
}

/// "Refresh Libraries": the server's libraries, keeping the selected ones it still has.
pub async fn refresh_libraries(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    let libraries = media::server_sync::fetch_libraries(server.id, &timezone().await?).await?;
    if libraries.is_empty() {
        toast(
            "warning",
            "No Libraries Found",
            Some("No movie or TV show libraries were found on the server."),
        )?;
        return Ok(Redirect::back());
    }
    // `array_intersect()`, which compares as strings
    let ids: Vec<String> = libraries
        .iter()
        .map(|library| library.get("id").map(scalar).unwrap_or_default())
        .collect();
    let existing: Vec<Value> = match server.selected_library_ids.as_ref().map(|json| &json.0) {
        Some(Value::Array(selected)) => selected.clone(),
        _ => Vec::new(),
    };
    let valid: Vec<Value> = existing
        .iter()
        .filter(|id| ids.contains(&scalar(id)))
        .cloned()
        .collect();
    let removed = existing.len() - valid.len();
    save_libraries(&server, &libraries, Some(valid)).await?;
    let mut message = format!("Found {} libraries.", libraries.len());
    if removed > 0 {
        message.push_str(&format!(" {removed} previously selected libraries no longer exist."));
    }
    toast("success", "Libraries Refreshed", Some(&message))?;
    Ok(Redirect::back())
}

/// "Flush Library".
pub async fn flush(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    laravel::abort_if(server.playlist_id.is_none(), 404)?;
    server_actions::flush(&server, fresh_timestamp().await?).await?;
    toast(
        "success",
        "Library Flushed",
        Some("All library content cleared. A fresh sync has been queued."),
    )?;
    Ok(Redirect::back())
}

/// "Cleanup Duplicates".
pub async fn cleanup_duplicates(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    laravel::abort_if(server.playlist_id.is_none(), 404)?;
    let stats = server_actions::cleanup_duplicate_series(&server, fresh_timestamp().await?).await?;
    if stats.duplicates == 0 {
        toast(
            "info",
            "No Duplicates Found",
            Some("No duplicate series were found for this media server."),
        )?;
    } else {
        toast(
            "success",
            "Cleanup Complete",
            Some(&format!(
                "Merged {} duplicate series and deleted {} orphaned entries.",
                stats.duplicates, stats.deleted
            )),
        )?;
    }
    Ok(Redirect::back())
}

/// The `deleting` hook: its playlist goes too (a query delete, so the playlist's own hooks
/// don't run).
async fn delete(server: &MediaServerIntegration) -> laravel::Result<()> {
    if let Some(playlist) = server.playlist_id {
        Playlist::query().filter(Playlist::id.eq(playlist)).delete().await?;
    }
    MediaServerIntegration::query()
        .filter(MediaServerIntegration::id.eq(server.id))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    delete(&server).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    for server in selected(&user, &input.keys).await? {
        delete(&server).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
