//! A media server's create and edit form (`CreateMediaServerIntegration`,
//! `EditMediaServerIntegration`, `MediaServerIntegrationResource::getFormSections()`): its
//! connection (with Emby and Jellyfin's user sign-in), what it imports and from which
//! libraries, AIOStreams' catalogs and stream selection, its schedule, its last sync, and the
//! Requests tab, with the buttons that test the connection and discover its libraries.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::Values;
use laravel::prelude::*;
use laravel::validation::{
    Field as InputField, InputValue, Rule, RuleError, Rules, Sometimes, ValidationRule, invalid,
};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{PATH, aio, emby, find, header_offered, plex, row_menu, scalar, timezone, type_options};
use crate::http::handlers::ui::content::series::{SeriesQuery, playlist_table as series_table};
use crate::http::handlers::ui::content::vods::{VodQuery, playlist_table as vod_table};
use crate::http::handlers::ui::resource::list::{fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Tone, fill_form, toast,
};
use crate::http::handlers::ui::resource::{Table, TableTab};
use crate::media::server_actions;
use crate::media::server_sync::{self, FormConnection, Login};
use crate::models::{AioStreamsMatchProfile, Channel, MediaServerIntegration, PlaylistRequestSetting, Series, User};
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// The video file extensions a new integration scans for.
const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "mkv", "avi", "mov", "wmv", "ts", "m4v"];

/// The types that connect to a server over the network.
const NETWORK_TYPES: [&str; 4] = ["emby", "jellyfin", "plex", "webdav"];

/// The types that sign in with an API key (or, Emby and Jellyfin, a server user).
const SERVER_TYPES: [&str; 3] = ["emby", "jellyfin", "plex"];

/// A media server's form page.
#[derive(Page)]
#[page("media-server-integrations/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// The server's movies or series (its relation managers), under tabs of their own.
    table: Option<Table>,
}

/// The server a field route serves: the one being edited, or none for `create`.
async fn find_or_new(user: &User, record: &str) -> laravel::Result<Option<MediaServerIntegration>> {
    if record == "create" {
        return Ok(None);
    }
    let id = record.parse().ok().or_abort(404)?;
    Ok(Some(find(user, id).await?))
}

/// The edit page.
pub async fn edit(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(movies): Query<VodQuery>,
    Query(series): Query<SeriesQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let server = find(&user, id).await?;
    let root = crate::http::base_url::root_url(&request);
    let mut actions = header_actions(&server);
    let mut form = form(&user, Some(&server)).await?;
    // The Plex Management and Networks tabs go before Requests
    let mut extra = Vec::new();
    let plex = plex::integration(&server).await?;
    if let Some(plex) = &plex {
        if plex.plex_management_enabled {
            actions.insert(0, plex::actions(&user, plex, &root).await?);
        }
        extra.push(plex::tab(plex).await?);
    }
    if server.kind != "aiostreams" {
        extra.push(plex::networks_tab(&server, &root).await?);
    }
    let at = form
        .tabs
        .iter()
        .position(|tab| tab.name == "requests")
        .unwrap_or(form.tabs.len());
    form.tabs.splice(at..at, extra);
    form.values.insert(
        "plex_management_enabled".to_owned(),
        json!(plex.is_some_and(|plex| plex.plex_management_enabled)),
    );
    let table = relation_table(&user, &server, &movies, &series, &root).await?;
    Ok(Edit {
        title: server.name.clone(),
        actions,
        form,
        table,
    }
    .render()
    .into_response())
}

/// The relation managers: the playlist's Movies and Series (an AIOStreams server's added
/// titles), and an Emby server's Managed Libraries, on a tab each with its count.
async fn relation_table(
    user: &User,
    server: &MediaServerIntegration,
    movies: &VodQuery,
    series: &SeriesQuery,
    root: &str,
) -> laravel::Result<Option<Table>> {
    let libraries = emby::offered(user, server);
    // AIOStreams lists only the titles added from its catalog (`AioStreams*RelationManager`)
    let aio = server.kind == "aiostreams";
    let counts = match server.playlist_id {
        Some(playlist) => {
            let mut movie_count = Channel::query().filter(Channel::playlist_id.eq(playlist) & Channel::is_vod.eq(true));
            let mut series_count = Series::query().filter(Series::playlist_id.eq(playlist));
            if aio {
                movie_count = movie_count.filter(Channel::is_custom.eq(true));
                series_count = series_count.filter(Series::is_custom.eq(true));
            }
            Some((movie_count.count().await? as i64, series_count.count().await? as i64))
        }
        None => None,
    };
    let mut tabs = Vec::new();
    if let Some((movie_count, series_count)) = counts {
        tabs.push(TableTab::new(
            "movies",
            &lang::get!("Movies"),
            Some(Icon::Film),
            Some(movie_count),
        ));
        tabs.push(TableTab::new(
            "series",
            &lang::get!("Series"),
            Some(Icon::Video),
            Some(series_count),
        ));
    }
    if libraries {
        tabs.push(TableTab::new(
            "libraries",
            &lang::get!("Managed Libraries"),
            Some(Icon::Layers),
            Some(emby::count(server.id).await?),
        ));
    }
    let active = match (movies.active_tab(), server.playlist_id) {
        (Some("libraries"), _) | (_, None) if libraries => "libraries",
        (Some("series"), Some(_)) => "series",
        (_, Some(_)) => "movies",
        (_, None) => return Ok(None),
    };
    let mut table = match (active, server.playlist_id, aio) {
        ("libraries", _, _) => emby::table(server, &movies.table()).await?,
        ("series", Some(playlist), true) => aio::series_table(user, playlist, series, root).await?,
        ("series", Some(playlist), false) => series_table(user, playlist, series, root).await?,
        (_, Some(playlist), true) => aio::movies_table(user, playlist, movies, root).await?,
        (_, Some(playlist), false) => vod_table(user, playlist, movies, root).await?,
        (_, None, _) => return Ok(None),
    };
    table.tabs = tabs;
    table.active_tab = Some(active.to_owned());
    Ok(Some(table))
}

/// The create page (`CreateMediaServerIntegration`).
pub async fn create(user: Authenticated<User>) -> laravel::Result<Response> {
    Ok(Edit {
        title: lang::get!("New media server"),
        actions: Vec::new(),
        form: form(&user, None).await?,
        table: None,
    }
    .render()
    .into_response())
}

/// `EditMediaServerIntegration::getHeaderActions()`: Browse Catalog for an enabled AIOStreams
/// addon, then the row's menu.
fn header_actions(server: &MediaServerIntegration) -> Vec<Action> {
    let key = server.id.to_string();
    let mut actions = Vec::new();
    if server.kind == "aiostreams" && server.enabled {
        actions.push(Action::visit("browse", "Browse Catalog", format!("{PATH}/{key}/browse")).icon(Icon::Play));
    }
    let mut offered = header_offered(server);
    offered.retain(|name| *name != "browse" && *name != "edit");
    let disabled: &[&str] = if server.status == "processing" { &["sync"] } else { &[] };
    let menu: Vec<Action> = row_menu()
        .into_iter()
        .map(|action| match action.name.as_str() {
            "view_playlist" => match server.playlist_id {
                Some(playlist) => {
                    Action::visit("view_playlist", "View Playlist", format!("/playlists/{playlist}")).icon(Icon::Eye)
                }
                None => action,
            },
            // Back to the list once it's gone
            "delete" => Action::delete("delete", "Delete", format!("{PATH}/{key}?to=index")).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
            _ => action,
        })
        .collect();
    actions.push(Action::group("actions", "Actions", menu).for_record(&key, &offered, disabled));
    actions
}

/// A library's checkbox: "Name [Movies] (12 items)", with its path below.
fn library_choice(library: &Value) -> Choice {
    let kind = match library.get("type").and_then(Value::as_str) {
        Some("movies") => lang::get!("Movies"),
        Some("tvshows") => lang::get!("TV Shows"),
        _ => lang::get!("Mixed"),
    };
    let name = library.get("name").map(scalar).unwrap_or_default();
    let count = library.get("item_count").and_then(Value::as_i64).unwrap_or(0);
    let items = if count > 0 {
        format!(" ({count} items)")
    } else {
        String::new()
    };
    let mut choice = Choice::new(
        &library.get("id").map(scalar).unwrap_or_default(),
        &format!("{name} [{kind}]{items}"),
    );
    if let Some(path) = library.get("path").map(scalar).filter(|path| !path.is_empty()) {
        choice = choice.description(&path);
    }
    choice
}

/// A catalog's checkbox: "Name [Series]", keyed as `aiostreamsCatalogKey()`.
fn catalog_choice(catalog: &Value) -> Choice {
    let kind = if catalog.get("type").and_then(Value::as_str) == Some("series") {
        "Series"
    } else {
        "Movie"
    };
    let name = catalog.get("name").map(scalar).unwrap_or_default();
    Choice::new(&catalog_key(catalog), &format!("{name} [{kind}]"))
}

/// `MediaServerIntegration::aiostreamsCatalogKey()`.
fn catalog_key(catalog: &Value) -> String {
    format!(
        "{}_{}",
        crate::support::json::to_string(&catalog["id"]),
        crate::support::json::to_string(&catalog["type"])
    )
}

fn list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

/// The form, its fields following the picked type.
async fn form(user: &User, server: Option<&MediaServerIntegration>) -> laravel::Result<Form> {
    let creating = server.is_none();
    let path = match server {
        Some(server) => format!("{PATH}/{}", server.id),
        None => format!("{PATH}/create"),
    };
    let kind = server.map_or("emby", |server| server.kind.as_str());
    let user_login = server.is_some_and(MediaServerIntegration::uses_user_login);
    let settings = GeneralSettings::load().await?;
    let tmdb_configured = settings.string("tmdb_api_key").is_some_and(|key| !key.is_empty());

    let types: Vec<(String, String)> = type_options()
        .into_iter()
        .filter(|(value, _)| *value != "local" || user.is_admin || kind == "local")
        .map(|(value, label)| (value.to_owned(), label))
        .collect();
    let mut type_field = Field::select("type", "Server Type", types)
        .default("emby")
        .disabled(!creating);
    for (value, port, ssl) in [
        ("emby", "8096", false),
        ("jellyfin", "8096", false),
        ("plex", "32400", false),
        ("local", "8096", false),
        ("webdav", "443", true),
        ("aiostreams", "8096", false),
    ] {
        type_field = type_field.sets_on_change(Some(json!(value)), &[("port", json!(port)), ("ssl", json!(ssl))]);
    }

    let mut name = Field::text("name", "Display Name").placeholder("e.g., Living Room Jellyfin");
    for (value, placeholder) in [
        ("local", "e.g., My Local Movies"),
        ("webdav", "e.g., TorBox or My NAS Media"),
        ("aiostreams", "e.g., My AIOStreams Setup"),
    ] {
        name = name.placeholder_when("type", value, placeholder);
    }

    let discover = FieldAction::new(
        "test_discover",
        "Test Connection & Discover Libraries",
        format!("{path}/test-discover"),
    )
    .icon(Icon::Signal)
    .sends(&[
        "type",
        "host",
        "port",
        "ssl",
        "api_key",
        "auth_method",
        "server_username",
        "server_password",
        "selected_library_ids",
    ]);
    let aiostreams_test = |name: &str, label: &str| {
        FieldAction::new(name, label, format!("{path}/test-aiostreams"))
            .icon(Icon::Signal)
            .sends(&["manifest_url", "aiostreams_selected_catalog_ids"])
    };

    let connection = FormSection::new(
        Some("Server Configuration"),
        vec![
            name,
            type_field,
            Field::text("host", "Host / IP Address")
                .placeholder("192.168.1.100 or media.example.com")
                .placeholder_when("type", "webdav", "webdav.torbox.app or 192.168.1.100")
                .visible_when_equals("type", json!(NETWORK_TYPES)),
            Field::number("port", "Port", Some(1), Some(65535))
                .default("8096")
                .help("e.g., 8096 for Emby/Jellyfin, 32400 for Plex")
                .help_when_all(
                    &[("type", json!("webdav"))],
                    "e.g., 443 for TorBox/remote WebDAV, 5005 for Synology, 80 for plain HTTP",
                )
                .visible_when_equals("type", json!(NETWORK_TYPES)),
            Field::toggle("ssl", "Use HTTPS")
                .help("Enable if your server uses SSL/TLS")
                .visible_when_equals("type", json!(NETWORK_TYPES)),
            Field::text("manifest_url", "Manifest URL")
                .placeholder("https://your-aiostreams-instance.com/stremio/uuid/token/manifest.json")
                .help("Paste your AIOStreams manifest URL. The auth tokens are embedded in the URL - no API key needed.")
                .column_span_full()
                .visible_when_equals("type", "aiostreams"),
            Field::buttons_row(
                "aiostreams_actions",
                vec![aiostreams_test("test_aiostreams", "Test Connection & Fetch Catalogs")],
            )
            .column_span_full()
            .visible_when_equals("type", "aiostreams"),
            Field::text("webdav_username", "WebDAV Username")
                .placeholder("username")
                .help("Username for WebDAV authentication")
                .visible_when_equals("type", "webdav"),
            Field::password("webdav_password", "WebDAV Password")
                .help("Password for WebDAV authentication")
                .visible_when_equals("type", "webdav"),
            Field::text("webdav_base_path", "Base Path")
                .placeholder("/ or /remote.php/webdav")
                .help("Optional URL path prefix for the WebDAV root (e.g. / for TorBox, /remote.php/webdav for Nextcloud)")
                .visible_when_equals("type", "webdav"),
            Field::toggle("skip_ssl_verify", "Skip SSL Verification")
                .help("Disable certificate verification for self-signed certs (local NAS). Leave off for remote services like TorBox.")
                .visible_when_equals("type", "webdav"),
            Field::buttons_row(
                "webdav_actions",
                vec![
                    FieldAction::new("test_webdav", "Test Connection", format!("{path}/test-webdav"))
                        .icon(Icon::Signal)
                        .sends(&[
                            "host",
                            "port",
                            "ssl",
                            "webdav_username",
                            "webdav_password",
                            "webdav_base_path",
                            "skip_ssl_verify",
                        ]),
                ],
            )
            .column_span_full()
            .visible_when_equals("type", "webdav"),
            Field::buttons(
                "auth_method",
                "Authentication",
                vec![
                    Choice::new("api_key", "API Key"),
                    Choice::new("user", "Username & Password"),
                ],
            )
            .default("api_key")
            .help("Use an API key created by a server administrator.")
            .help_when_all(
                &[("auth_method", json!("user"))],
                "Sign in with any server user account. Syncing and scheduled syncs work fully with a regular user. An admin API key is only needed for Managed Libraries and for the \"Scan media server library after sync\" option in Stream File Settings.",
            )
            .column_span_full()
            .visible_when_equals("type", json!(["emby", "jellyfin"])),
            Field::text("server_username", "Username")
                .visible_when_equals("type", json!(["emby", "jellyfin"]))
                .visible_when_equals("auth_method", "user"),
            Field::password("server_password", "Password")
                .help(if user_login {
                    "Leave blank to keep the current session. The password is only used to sign in and is never stored."
                } else {
                    "Only used to sign in. The password is never stored."
                })
                .visible_when_equals("type", json!(["emby", "jellyfin"]))
                .visible_when_equals("auth_method", "user"),
            Field::password("api_key", "API Key/Token")
                .help(if !creating && !user_login {
                    "Leave blank to keep existing API key"
                } else if kind == "plex" {
                    "See Plex Docs for instructions on finding your token"
                } else {
                    "Generate an API key in your media server's dashboard under Settings > API Keys"
                })
                .visible_when_equals("type", json!(SERVER_TYPES))
                .hidden_when_all(&[("auth_method", json!("user")), ("type", json!(["emby", "jellyfin"]))])
                .column_span_full(),
            Field::buttons_row("server_actions", vec![discover.clone()])
                .column_span_full()
                .visible_when_equals("type", json!(SERVER_TYPES)),
        ],
    )
    .description(match kind {
        "local" => "Configure your local media library paths",
        "webdav" => "Configure your WebDAV server connection and media library paths",
        "aiostreams" => "Configure your AIOStreams addon - paste your manifest URL to connect",
        _ => "Configure your media server connection",
    })
    .columns(2);

    let import = FormSection::new(
        Some("Import Settings"),
        vec![
            Field::toggle("enabled", "Enabled")
                .help("Disable to pause syncing without deleting the integration")
                .on()
                .column_span_full(),
            Field::toggle("import_movies", "Import Movies")
                .help("Sync movies as VOD channels")
                .on()
                .visible_when("enabled")
                .visible_when_equals("type", json!(["emby", "jellyfin", "plex", "local", "webdav"])),
            Field::toggle("import_series", "Import Series")
                .help("Sync TV series with episodes")
                .on()
                .visible_when("enabled")
                .visible_when_equals("type", json!(["emby", "jellyfin", "plex", "local", "webdav"])),
            Field::select(
                "genre_handling",
                "Genre Handling",
                [
                    ("primary".to_owned(), "Primary Genre Only (recommended)".to_owned()),
                    ("all".to_owned(), "All Genres (creates duplicates)".to_owned()),
                ],
            )
            .default("primary")
            .help("How to handle content with multiple genres")
            .column_span_full()
            .visible_when("enabled")
            .visible_when_equals("type", json!(["emby", "jellyfin", "plex", "local", "webdav"])),
        ],
    )
    .description("Control what content is synced from the media server")
    .columns(2);

    let webdav = kind == "webdav";
    let mut path_defaults = BTreeMap::new();
    path_defaults.insert("type".to_owned(), json!("movies"));
    let local = FormSection::new(
        Some(if webdav { "WebDAV Media Libraries" } else { "Local Media Libraries" }),
        vec![
            Field::repeater(
                "local_media_paths",
                "Media Library Paths",
                vec![
                    Field::text("name", "Library Name").placeholder("e.g., Movies, TV Shows"),
                    Field::text("path", if webdav { "WebDAV Path" } else { "Container Path" })
                        .placeholder(if webdav { "/movies" } else { "/media/movies" })
                        .help(if webdav { "Path on the WebDAV server" } else { "Path inside the Docker container" }),
                    Field::select(
                        "type",
                        "Content Type",
                        [
                            ("movies".to_owned(), "Movies only".to_owned()),
                            ("tvshows".to_owned(), "TV Shows only".to_owned()),
                            ("both".to_owned(), "Both (auto-detect)".to_owned()),
                        ],
                    )
                    .default("movies")
                    .help("Use \"Both\" when movies and TV shows are mixed in the same directory"),
                ],
                3,
            )
            .repeater_items("Add Library Path", &["name"], "New Library", path_defaults)
            .reorderable()
            .column_span_full(),
            Field::toggle("scan_recursive", "Scan Recursively")
                .help("Scan subdirectories for media files")
                .on(),
            Field::toggle("auto_fetch_metadata", "Auto-Fetch Metadata")
                .help("Automatically lookup TMDB metadata after sync completes (Local & WebDAV)")
                .on(),
            Field::toggle("use_torrent_parser", "Torrent/NZB Title Parsing")
                .help("Smart parsing of torrent-style filenames.")
                .info("Recommended for TorBox and other remote WebDAV services. Groups individual episode downloads into proper series."),
            Field::select(
                "metadata_source",
                "Metadata Source",
                [
                    ("filename_only".to_owned(), "Filename Only (No External Lookup)".to_owned()),
                    ("tmdb".to_owned(), "TMDB (The Movie Database)".to_owned()),
                ],
            )
            .default("tmdb")
            .help("Where to fetch metadata for discovered content (requires TMDB API key in Settings)")
            .column_span_full(),
            Field::tags("video_extensions", "Video File Extensions", &[])
                .placeholder("Add extension...")
                .help("File extensions to scan for (without dots)")
                .column_span_full(),
            Field::buttons_row(
                "local_actions",
                vec![
                    FieldAction::new("scan_local", "Scan & Discover Libraries", format!("{path}/scan-local"))
                        .icon(Icon::Search)
                        .sends(&[
                            "type",
                            "host",
                            "port",
                            "ssl",
                            "webdav_username",
                            "webdav_password",
                            "webdav_base_path",
                            "skip_ssl_verify",
                            "local_media_paths",
                            "scan_recursive",
                            "video_extensions",
                        ]),
                ],
            )
            .column_span_full(),
        ],
    )
    .description(if webdav {
        "Configure paths to your media files on the WebDAV server. Example paths: /movies, /tvshows, /media/movies"
    } else {
        "Configure paths to your local media files. Important: These paths must be accessible within the Docker container. Mount your media directories in your docker-compose.yml file, e.g. /path/on/host/movies:/media/movies"
    })
    .columns(3)
    .visible_when_equals("type", json!(["local", "webdav"]));

    let libraries = server
        .and_then(|server| server.available_libraries.as_ref())
        .map(|json| list(Some(&json.0)))
        .unwrap_or_default();
    let selected: Vec<String> = server
        .and_then(|server| server.selected_library_ids.as_ref())
        .map(|json| list(Some(&json.0)).iter().map(scalar).collect())
        .unwrap_or_default();
    let library_status = if libraries.is_empty() {
        Field::callout(
            "library_status",
            Some("No libraries discovered yet."),
            "Click \"Test Connection & Discover Libraries\" to discover available libraries.",
            Tone::Warning,
        )
    } else {
        Field::callout(
            "library_status",
            None,
            format!(
                "Found {} libraries. {} selected for import.\nSelect the libraries you want to sync content from.",
                libraries.len(),
                selected.len()
            ),
            Tone::Info,
        )
    };
    let library_selection = FormSection::new(
        Some("Library Selection"),
        vec![
            Field::hidden("available_libraries", json!([])),
            Field::hidden("library_choices", json!([])),
            library_status,
            Field::buttons_row(
                "library_actions",
                vec![FieldAction {
                    name: "discover_libraries".to_owned(),
                    ..discover
                }],
            ),
            Field::checkboxes("selected_library_ids", "Libraries to Import", Vec::new())
                .options_from_field("library_choices")
                .bulk_toggleable(),
        ],
    )
    .description("Select which libraries to import from your media server")
    .visible_when_equals("type", json!(SERVER_TYPES));

    let catalogs = server
        .and_then(|server| server.aiostreams_catalogs.as_ref())
        .map(|json| list(Some(&json.0)))
        .unwrap_or_default();
    let catalog_status = if catalogs.is_empty() {
        Field::callout(
            "catalog_status",
            Some("No catalogs discovered yet."),
            "Click \"Fetch Catalogs\" to discover available catalogs.",
            Tone::Warning,
        )
    } else {
        let enabled = if server.is_some_and(|server| server.aiostreams_enable_all_catalogs) {
            catalogs.len()
        } else {
            server
                .and_then(|server| server.aiostreams_selected_catalog_ids.as_ref())
                .map_or(0, |json| list(Some(&json.0)).len())
        };
        Field::callout(
            "catalog_status",
            None,
            format!(
                "Found {} catalogs. {enabled} enabled for users.\nSelect the catalogs you want to expose to users.",
                catalogs.len()
            ),
            Tone::Info,
        )
    };
    let all_catalogs: Vec<Value> = catalogs.iter().map(catalog_key).map(Value::from).collect();
    let mut aiostreams = vec![
        FormSection::new(
            Some("Available Catalogs"),
            vec![
                Field::hidden("aiostreams_catalogs", json!([])),
                Field::hidden("catalog_choices", json!([])),
                catalog_status,
                Field::buttons_row(
                    "catalog_actions",
                    vec![aiostreams_test("fetch_catalogs", "Fetch Catalogs")],
                ),
                Field::toggle("aiostreams_enable_all_catalogs", "Enable All Catalogs")
                    .help("When on, all current and future catalogs are automatically available. Turn off to select specific catalogs manually.")
                    .on()
                    .sets_on_change(Some(json!(false)), &[("aiostreams_selected_catalog_ids", json!(all_catalogs))])
                    .sets_on_change(Some(json!(true)), &[("aiostreams_selected_catalog_ids", json!([]))]),
                Field::checkboxes("aiostreams_selected_catalog_ids", "Catalogs to Expose", Vec::new())
                    .options_from_field("catalog_choices")
                    .bulk_toggleable()
                    .visible_when_equals("aiostreams_enable_all_catalogs", false),
            ],
        )
        .description("Catalogs discovered from your AIOStreams manifest URL.")
        .visible_when_equals("type", "aiostreams"),
    ];
    if tmdb_configured {
        aiostreams.push(
            FormSection::new(
                Some("Metadata"),
                vec![Field::toggle("aiostreams_tmdb_enrich", "Enrich metadata with TMDB")
                    .help("When on, the AIOStreams metadata proxy adds a full cast list (with photos), a transparent title logo, and season posters and overviews from TMDB, so playback apps show the same rich detail pages as your other content.")
                    .on()],
            )
            .description("Enrich AIOStreams movie and series details with data from TMDB.")
            .visible_when_equals("type", "aiostreams"),
        );
    }
    let profiles: Vec<(String, String)> = AioStreamsMatchProfile::query()
        .filter(AioStreamsMatchProfile::user_id.eq(user.id))
        .order_by(AioStreamsMatchProfile::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|profile| (profile.id.to_string(), profile.name))
        .collect();
    aiostreams.push(
        FormSection::new(
            Some("Stream Selection"),
            vec![
                Field::select("aiostreams_movie_profile_id", "Movies", profiles.clone()).placeholder("Built-in ranking"),
                Field::select("aiostreams_series_profile_id", "Series", profiles).placeholder("Built-in ranking"),
            ],
        )
        .description("Default match profiles for the streams auto-selected when titles are added to your library or rescanned. Without a profile, the built-in ranking is used (cached first, then highest resolution).")
        .columns(2)
        .visible_when_equals("type", "aiostreams"),
    );

    let aiostreams_kind = kind == "aiostreams";
    let schedule = FormSection::new(
        Some("Sync Schedule"),
        vec![
            Field::toggle("auto_sync", if aiostreams_kind { "Auto Refresh" } else { "Auto Sync" })
                .help(if aiostreams_kind {
                    "Automatically refresh the manifest on schedule."
                } else {
                    "Automatically sync content on schedule"
                })
                .on(),
            Field::select(
                "sync_interval",
                "Sync Interval",
                [
                    ("0 * * * *", "Every hour"),
                    ("0 */3 * * *", "Every 3 hours"),
                    ("0 */6 * * *", "Every 6 hours"),
                    ("0 */12 * * *", "Every 12 hours"),
                    ("0 0 * * *", "Once daily (midnight)"),
                    ("0 0 * * 0", "Once weekly (Sunday)"),
                ]
                .map(|(value, label)| (value.to_owned(), label.to_owned())),
            )
            .default("0 */6 * * *")
            .disabled_when("auto_sync", false),
        ],
    )
    .description(if aiostreams_kind {
        "Configure how often the AIOStreams manifest is automatically refreshed to pick up changes."
    } else {
        "Configure automatic sync schedule"
    })
    .columns(2);

    // The Browse Catalog section's link is the page's Browse Catalog header action
    let mut import_sections = vec![import, local, library_selection];
    import_sections.extend(aiostreams);

    let mut tabs = vec![
        FormTab::new("connection", "Connection", vec![connection]).icon(Icon::Signal),
        FormTab::new("import", "Import", import_sections).icon(Icon::Download),
        FormTab::new("schedule", "Schedule", vec![schedule]).icon(Icon::CalendarDays),
    ];
    if let Some(server) = server {
        if !aiostreams_kind {
            let timezone = timezone().await?;
            let now = fresh_timestamp().await?;
            let synced = server
                .last_synced_at
                .map_or_else(|| "Never".to_owned(), |at| since(at, now, &timezone));
            let stats = server.sync_stats.as_ref().map_or_else(
                || "No sync data".to_owned(),
                |json| {
                    let count = |key: &str| json.0.get(key).and_then(Value::as_i64).unwrap_or(0);
                    format!(
                        "{} movies, {} series, {} episodes",
                        count("movies_synced"),
                        count("series_synced"),
                        count("episodes_synced")
                    )
                },
            );
            tabs.push(
                FormTab::new(
                    "status",
                    "Status",
                    vec![
                        FormSection::new(
                            Some("Sync Status"),
                            vec![
                                Field::display("last_synced_at", "Last Synced", synced),
                                Field::display("sync_stats_summary", "Last Sync Stats", stats),
                            ],
                        )
                        .description("Information about the last sync operation")
                        .columns(2),
                    ],
                )
                .icon(Icon::CircleHelp),
            );
        }
        if user.has_permission("use_integrations") && !aiostreams_kind {
            tabs.push(
                FormTab::new(
                    "requests",
                    "Requests",
                    vec![FormSection::new(
                        Some("Content Requests"),
                        vec![Field::toggle("request_enabled", "Enable Content Requests").help("When enabled, guests on this playlist will see the Request Content page and can submit requests to your configured Sonarr/Radarr integrations.")],
                    )
                    .description("Allow guests to browse and request content from your Sonarr and Radarr servers on this playlist.")],
                )
                .icon(Icon::SquarePlus),
            );
        }
    }

    Ok(Form {
        url: if creating { PATH.to_owned() } else { path },
        method: if creating { Method::Post } else { Method::Put },
        tabs,
        values: match server {
            Some(server) => values(server).await?,
            None => BTreeMap::from([
                ("type".to_owned(), json!("emby")),
                ("port".to_owned(), json!("8096")),
                ("video_extensions".to_owned(), json!(VIDEO_EXTENSIONS)),
                (
                    "local_media_paths".to_owned(),
                    json!([{"name": "", "path": "", "type": "movies"}]),
                ),
            ]),
        },
        submit_label: if creating { "Create" } else { "Save changes" }.to_owned(),
    }
    .rules_from::<ServerForm>())
}

/// The edit form's values (`mutateFormDataBeforeFill()`), its secrets left blank.
async fn values(server: &MediaServerIntegration) -> laravel::Result<BTreeMap<String, Value>> {
    let json_of = |value: &Option<laravel::db::Json<Value>>| value.as_ref().map_or(Value::Null, |json| json.0.clone());
    let libraries = server
        .available_libraries
        .as_ref()
        .map(|json| list(Some(&json.0)))
        .unwrap_or_default();
    let catalogs = server
        .aiostreams_catalogs
        .as_ref()
        .map(|json| list(Some(&json.0)))
        .unwrap_or_default();
    let selected: Vec<String> = server
        .selected_library_ids
        .as_ref()
        .map(|json| list(Some(&json.0)).iter().map(scalar).collect())
        .unwrap_or_default();
    let catalog_ids: Vec<String> = server
        .aiostreams_selected_catalog_ids
        .as_ref()
        .map(|json| list(Some(&json.0)).iter().map(scalar).collect())
        .unwrap_or_default();
    let request_enabled = match server.playlist_id {
        Some(playlist) => PlaylistRequestSetting::query()
            .filter(PlaylistRequestSetting::playlist_id.eq(playlist))
            .first()
            .await?
            .is_some_and(|settings| settings.enabled),
        None => false,
    };
    Ok(BTreeMap::from([
        ("name".to_owned(), json!(server.name)),
        ("type".to_owned(), json!(server.kind)),
        ("host".to_owned(), json!(server.host)),
        ("port".to_owned(), json!(server.port.to_string())),
        ("ssl".to_owned(), json!(server.ssl)),
        ("manifest_url".to_owned(), json!(server.manifest_url)),
        ("webdav_username".to_owned(), json!(server.webdav_username)),
        ("webdav_base_path".to_owned(), json!(server.webdav_base_path)),
        ("skip_ssl_verify".to_owned(), json!(server.skip_ssl_verify)),
        ("auth_method".to_owned(), json!(server.auth_method)),
        ("server_username".to_owned(), json!(server.server_username)),
        ("enabled".to_owned(), json!(server.enabled)),
        ("import_movies".to_owned(), json!(server.import_movies)),
        ("import_series".to_owned(), json!(server.import_series)),
        ("genre_handling".to_owned(), json!(server.genre_handling)),
        ("local_media_paths".to_owned(), json_of(&server.local_media_paths)),
        ("scan_recursive".to_owned(), json!(server.scan_recursive)),
        ("auto_fetch_metadata".to_owned(), json!(server.auto_fetch_metadata)),
        ("use_torrent_parser".to_owned(), json!(server.use_torrent_parser)),
        ("metadata_source".to_owned(), json!(server.metadata_source)),
        ("video_extensions".to_owned(), json_of(&server.video_extensions)),
        (
            "library_choices".to_owned(),
            json!(libraries.iter().map(library_choice).collect::<Vec<_>>()),
        ),
        ("available_libraries".to_owned(), json!(libraries)),
        ("selected_library_ids".to_owned(), json!(selected)),
        (
            "catalog_choices".to_owned(),
            json!(catalogs.iter().map(catalog_choice).collect::<Vec<_>>()),
        ),
        ("aiostreams_catalogs".to_owned(), json!(catalogs)),
        (
            "aiostreams_enable_all_catalogs".to_owned(),
            json!(server.aiostreams_enable_all_catalogs),
        ),
        ("aiostreams_selected_catalog_ids".to_owned(), json!(catalog_ids)),
        (
            "aiostreams_tmdb_enrich".to_owned(),
            json!(server.aiostreams_tmdb_enrich),
        ),
        (
            "aiostreams_movie_profile_id".to_owned(),
            json!(server.aiostreams_movie_profile_id.map(|id| id.to_string())),
        ),
        (
            "aiostreams_series_profile_id".to_owned(),
            json!(server.aiostreams_series_profile_id.map(|id| id.to_string())),
        ),
        ("auto_sync".to_owned(), json!(server.auto_sync)),
        ("sync_interval".to_owned(), json!(server.sync_interval)),
        ("request_enabled".to_owned(), json!(request_enabled)),
    ]))
}

/// The form's fields, each sent only while it's drawn and visible.
#[laravel::input]
#[validate(anyone, rules = Self::rules)]
pub struct ServerForm {
    #[validate(required, max_length(255), label = "Display Name")]
    name: Sometimes<String>,
    #[serde(rename = "type")]
    #[validate(
        required,
        one_of(["emby", "jellyfin", "plex", "local", "webdav", "aiostreams"]),
        label = "Server Type"
    )]
    kind: Sometimes<String>,
    #[validate(required, max_length(255), label = "Host / IP Address")]
    host: Sometimes<String>,
    #[validate(required, min_value(1), max_value(65535), label = "Port")]
    port: Sometimes<i64>,
    ssl: Sometimes<bool>,
    #[validate(required, url, max_length(1024), label = "Manifest URL")]
    manifest_url: Sometimes<String>,
    webdav_username: Sometimes<Option<String>>,
    webdav_password: Sometimes<Option<String>>,
    webdav_base_path: Sometimes<Option<String>>,
    skip_ssl_verify: Sometimes<bool>,
    #[validate(one_of(["api_key", "user"]), label = "Authentication")]
    auth_method: Sometimes<String>,
    #[validate(required, max_length(255), label = "Username")]
    server_username: Sometimes<String>,
    server_password: Sometimes<Option<String>>,
    api_key: Sometimes<Option<String>>,
    enabled: Sometimes<bool>,
    import_movies: Sometimes<bool>,
    import_series: Sometimes<bool>,
    #[validate(required, one_of(["primary", "all"]), label = "Genre Handling")]
    genre_handling: Sometimes<String>,
    local_media_paths: Sometimes<Vec<LibraryPath>>,
    scan_recursive: Sometimes<bool>,
    auto_fetch_metadata: Sometimes<bool>,
    use_torrent_parser: Sometimes<bool>,
    #[validate(required, one_of(["filename_only", "tmdb"]), label = "Metadata Source")]
    metadata_source: Sometimes<String>,
    video_extensions: Sometimes<Vec<String>>,
    available_libraries: Sometimes<Vec<Value>>,
    // Required while the server imports (`ServerForm::rules`)
    selected_library_ids: Sometimes<Vec<String>>,
    aiostreams_catalogs: Sometimes<Vec<Value>>,
    aiostreams_enable_all_catalogs: Sometimes<bool>,
    aiostreams_selected_catalog_ids: Sometimes<Vec<String>>,
    aiostreams_tmdb_enrich: Sometimes<bool>,
    aiostreams_movie_profile_id: Sometimes<Option<String>>,
    aiostreams_series_profile_id: Sometimes<Option<String>>,
    auto_sync: Sometimes<bool>,
    #[validate(
        required,
        one_of(["0 * * * *", "0 */3 * * *", "0 */6 * * *", "0 */12 * * *", "0 0 * * *", "0 0 * * 0"]),
        label = "Sync Interval"
    )]
    sync_interval: Sometimes<String>,
    request_enabled: Sometimes<bool>,
    plex_management_enabled: Sometimes<bool>,
}

impl ServerForm {
    /// The rules that hang on the server's type and stored login: an API key for a new
    /// Emby, Jellyfin or Plex server, or one leaving a user login, and libraries discovered
    /// and picked while it imports.
    async fn rules(&self, request: &Request, mut rules: Rules) -> laravel::Result<Rules> {
        let stored = match request.route_as::<i64>("record") {
            Ok(id) => MediaServerIntegration::find(id).await?,
            Err(_) => None,
        };
        let kind = match (self.kind.present(), &stored) {
            (Some(kind), None) => kind.clone(),
            (_, Some(server)) => server.kind.clone(),
            (None, None) => return Ok(rules),
        };
        if !SERVER_TYPES.contains(&kind.as_str()) {
            return Ok(rules);
        }
        let user_login = matches!(kind.as_str(), "emby" | "jellyfin")
            && self.auth_method.present().is_some_and(|method| method == "user");
        if !user_login && stored.as_ref().is_none_or(MediaServerIntegration::uses_user_login) {
            rules = rules
                .field("api_key", [Rule::required()])
                .label("api_key", "API Key/Token")
                .checked_when_missing("api_key");
        }
        let flag = |value: &Sometimes<bool>| value.present().copied();
        let importing = flag(&self.enabled).unwrap_or(true)
            && (flag(&self.import_movies).unwrap_or(false) || flag(&self.import_series).unwrap_or(false));
        if importing {
            rules = rules
                .field("selected_library_ids", [Rule::custom(LibrariesPicked)])
                .checked_when_missing("selected_library_ids");
        }
        Ok(rules)
    }
}

/// A server that imports needs its libraries discovered (by the test connection button),
/// and at least one of them picked.
struct LibrariesPicked;

impl ValidationRule for LibrariesPicked {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let filled = |value: Option<&InputValue>| {
            value
                .and_then(InputValue::as_array)
                .is_some_and(|items| !items.is_empty())
        };
        if !filled(field.get("available_libraries")) {
            return Err(
                field.reject("Libraries must be discovered before saving. Use the test connection button above.")
            );
        }
        if !filled(field.value) {
            return Err(field.reject("Please select at least one library to import."));
        }
        Ok(())
    }

    fn implicit(&self) -> bool {
        true
    }
}

/// A local or WebDAV library path (a repeater card).
#[laravel::input]
pub struct LibraryPath {
    #[validate(required, label = "Library Name")]
    name: String,
    #[validate(required, label = "Path")]
    path: String,
    #[serde(rename = "type")]
    #[validate(required, one_of(["movies", "tvshows", "both"]), label = "Content Type")]
    kind: String,
}

fn present<T>(value: Sometimes<T>) -> Option<T> {
    match value {
        Sometimes::Present(value) => Some(value),
        Sometimes::Missing => None,
    }
}

fn filled(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// A profile select's value: one of the user's own profiles, or none.
async fn profile(user: &User, field: &str, value: Option<String>) -> laravel::Result<Option<i64>> {
    let Some(id) = value.and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(None);
    };
    let owned = AioStreamsMatchProfile::query()
        .filter(AioStreamsMatchProfile::id.eq(id) & AioStreamsMatchProfile::user_id.eq(user.id))
        .exists()
        .await?;
    if !owned {
        invalid!(field.to_owned() => lang::get!("The selected :attribute is invalid.", attribute = lang::get!(if field.contains("movie") { "Movies" } else { "Series" })));
    }
    Ok(Some(id))
}

/// What a sign-in resolved to (`resolveUserLogin()`'s attributes), or why it failed.
enum UserLogin {
    Resolved {
        api_key: String,
        server_username: String,
        server_user_id: String,
    },
    Failed(String),
}

/// `requiresServerPassword()`: always for a new login, and again when the username changes or
/// the stored session token is missing.
fn requires_password(username: &str, server: Option<&MediaServerIntegration>) -> bool {
    match server {
        Some(server) if server.uses_user_login() => {
            server.api_key.as_deref().is_none_or(str::is_empty)
                || username.to_lowercase() != server.server_username.as_deref().unwrap_or_default().to_lowercase()
        }
        _ => true,
    }
}

/// `resolveUserLogin()`: a sign-in as a server user, or the record's session when no new
/// password is needed. The password is never stored.
async fn resolve_user_login(
    connection: &FormConnection,
    username: Option<&str>,
    password: Option<&str>,
    server: Option<&MediaServerIntegration>,
) -> UserLogin {
    let Some(username) = username.filter(|username| !username.trim().is_empty()) else {
        return UserLogin::Failed(lang::get!("Enter the server username."));
    };
    let Some(password) = password.filter(|password| !password.is_empty()) else {
        if requires_password(username, server) {
            return UserLogin::Failed(lang::get!("Enter the password to sign in."));
        }
        let server = server.expect("a stored login has a record");
        return UserLogin::Resolved {
            api_key: server.api_key.clone().unwrap_or_default(),
            server_username: server.server_username.clone().unwrap_or_default(),
            server_user_id: server.server_user_id.clone().unwrap_or_default(),
        };
    };
    match server_sync::authenticate_by_name(connection, username, password).await {
        Login::SignedIn { access_token, user_id } => UserLogin::Resolved {
            api_key: access_token,
            server_username: username.to_owned(),
            server_user_id: user_id,
        },
        Login::Failed(message) => UserLogin::Failed(message),
    }
}

fn sign_in_failed(message: &str) -> laravel::Result<Redirect> {
    toast("error", "Sign In Failed", Some(message))?;
    Ok(Redirect::back())
}

/// Saves the form (`mutateFormDataBeforeSave()`, `applyAuthMethod()` and `afterSave()`), or
/// creates the integration (`mutateFormDataBeforeCreate()`) and starts its first sync.
async fn save(user: &User, server: Option<&MediaServerIntegration>, input: ServerForm) -> laravel::Result<Redirect> {
    let kind = match server {
        Some(server) => server.kind.clone(),
        None => present(input.kind).or_abort(422)?,
    };
    laravel::abort_if(kind == "aiostreams" && !crate::config::aiostreams_enabled(), 422)?;
    // Local Media reads any folder on this server (GHSA-p56r-j98w-p8p6)
    laravel::abort_if(server.is_none() && kind == "local" && !user.is_admin, 403)?;
    let mut values = Values::new();
    if let Some(name) = present(input.name) {
        values = values.set("name", name);
    }
    let host = present(input.host);
    let port = present(input.port);
    let ssl = present(input.ssl);
    if let Some(host) = &host {
        values = values.set("host", host);
    }
    if let Some(port) = port {
        values = values.set("port", port);
    }
    if let Some(ssl) = ssl {
        values = values.set("ssl", ssl);
    }
    if let Some(url) = present(input.manifest_url) {
        values = values.set("manifest_url", url);
    }
    if let Some(username) = present(input.webdav_username) {
        values = values.set("webdav_username", filled(username));
    }
    // Blank keeps the stored password (`dehydrateStateUsing()`)
    if let Some(password) = present(input.webdav_password)
        .flatten()
        .and_then(|password| filled(Some(password)))
    {
        values = values.set("webdav_password", password);
    }
    if let Some(base_path) = present(input.webdav_base_path) {
        values = values.set("webdav_base_path", filled(base_path));
    }
    if let Some(skip) = present(input.skip_ssl_verify) {
        values = values.set("skip_ssl_verify", skip);
    }

    // `applyAuthMethod()`
    let auth_method = present(input.auth_method);
    let api_key = present(input.api_key).flatten().and_then(|key| filled(Some(key)));
    if matches!(kind.as_str(), "emby" | "jellyfin") && auth_method.as_deref() == Some("user") {
        let connection = FormConnection {
            id: server.map(|server| server.id),
            user_id: user.id,
            kind: kind.clone(),
            host: host.clone().or_else(|| server.and_then(|server| server.host.clone())),
            port: port
                .map(|port| port as i32)
                .or_else(|| server.map(|server| server.port)),
            ssl: ssl.unwrap_or_else(|| server.is_some_and(|server| server.ssl)),
            ..FormConnection::default()
        };
        let username = present(input.server_username);
        let password = present(input.server_password).flatten();
        match resolve_user_login(&connection, username.as_deref(), password.as_deref(), server).await {
            UserLogin::Resolved {
                api_key,
                server_username,
                server_user_id,
            } => {
                values = values.set("api_key", api_key);
                values = values.set("auth_method", "user");
                values = values.set("server_username", server_username);
                values = values.set("server_user_id", server_user_id);
            }
            UserLogin::Failed(message) => return sign_in_failed(&message),
        }
    } else {
        if let Some(api_key) = api_key {
            values = values.set("api_key", api_key);
        }
        if matches!(kind.as_str(), "emby" | "jellyfin") {
            values = values.set("auth_method", "api_key");
            values = values.set("server_username", None::<String>);
            values = values.set("server_user_id", None::<String>);
        }
    }

    let enabled = present(input.enabled);
    let import_movies = present(input.import_movies);
    let import_series = present(input.import_series);
    if let Some(enabled) = enabled {
        values = values.set("enabled", enabled);
    }
    if let Some(movies) = import_movies {
        values = values.set("import_movies", movies);
    }
    if let Some(series) = import_series {
        values = values.set("import_series", series);
    }
    if let Some(handling) = present(input.genre_handling) {
        values = values.set("genre_handling", handling);
    }
    if let Some(paths) = present(input.local_media_paths) {
        let paths: Vec<Value> = paths
            .into_iter()
            .map(|path| json!({"name": path.name, "path": path.path, "type": path.kind}))
            .collect();
        values = values.set("local_media_paths", json!(paths));
    }
    if let Some(recursive) = present(input.scan_recursive) {
        values = values.set("scan_recursive", recursive);
    }
    if let Some(fetch) = present(input.auto_fetch_metadata) {
        values = values.set("auto_fetch_metadata", fetch);
    }
    if let Some(parser) = present(input.use_torrent_parser) {
        values = values.set("use_torrent_parser", parser);
    }
    if let Some(source) = present(input.metadata_source) {
        values = values.set("metadata_source", source);
    }
    if let Some(extensions) = present(input.video_extensions) {
        values = values.set("video_extensions", json!(extensions));
    }

    let available = present(input.available_libraries);
    let selected = present(input.selected_library_ids);
    if let Some(available) = available {
        values = values.set("available_libraries", json!(available));
    }
    if let Some(selected) = selected {
        values = values.set("selected_library_ids", json!(selected));
    }

    if let Some(catalogs) = present(input.aiostreams_catalogs) {
        values = values.set("aiostreams_catalogs", json!(catalogs));
    }
    if let Some(all) = present(input.aiostreams_enable_all_catalogs) {
        values = values.set("aiostreams_enable_all_catalogs", all);
        // `afterStateUpdated()` clears the selection while every catalog is on
        if all {
            values = values.set("aiostreams_selected_catalog_ids", None::<laravel::db::Json<Value>>);
        }
    }
    if let Some(selected) = present(input.aiostreams_selected_catalog_ids) {
        values = values.set("aiostreams_selected_catalog_ids", json!(selected));
    }
    if let Some(enrich) = present(input.aiostreams_tmdb_enrich) {
        values = values.set("aiostreams_tmdb_enrich", enrich);
    }
    if let Some(id) = present(input.aiostreams_movie_profile_id) {
        let id = profile(user, "aiostreams_movie_profile_id", id).await?;
        values = values.set("aiostreams_movie_profile_id", id);
    }
    if let Some(id) = present(input.aiostreams_series_profile_id) {
        let id = profile(user, "aiostreams_series_profile_id", id).await?;
        values = values.set("aiostreams_series_profile_id", id);
    }
    if let Some(auto_sync) = present(input.auto_sync) {
        values = values.set("auto_sync", auto_sync);
    }
    if let Some(enabled) = present(input.plex_management_enabled)
        && kind == "plex"
    {
        values = values.set("plex_management_enabled", enabled);
    }
    if let Some(interval) = present(input.sync_interval) {
        values = values.set("sync_interval", interval);
    }

    let now = fresh_timestamp().await?;
    match server {
        Some(server) => {
            MediaServerIntegration::query()
                .filter(MediaServerIntegration::id.eq(server.id))
                .update_values(values.set("updated_at", now))
                .await?;
            // `afterSave()`: the playlist's Requests switch
            if let (Some(playlist), Some(enabled)) = (server.playlist_id, present(input.request_enabled))
                && user.has_permission("use_integrations")
            {
                save_requests(server, playlist, enabled, now).await?;
            }
            toast("success", "Saved", None)?;
        }
        None => {
            // Local media has no network fields (`mutateFormDataBeforeCreate()`)
            if kind == "local" && port.is_none() {
                values = values.set("port", 0);
            }
            let id = laravel::db::table("media_server_integrations")
                .insert_get_id(
                    values
                        .set("type", kind)
                        .set("user_id", user.id)
                        .set("status", "processing")
                        .set("created_at", now)
                        .set("updated_at", now),
                    "id",
                )
                .await?;
            // The `created` hook: its first sync
            let created = MediaServerIntegration::query().find(id).await?.or_abort(404)?;
            server_actions::sync(&created, now).await?;
            toast("success", "Created", None)?;
        }
    }
    Ok(Redirect::to(PATH))
}

/// `PlaylistRequestSetting::updateOrCreate(['playlist_id' => ...])`.
async fn save_requests(
    server: &MediaServerIntegration,
    playlist: i64,
    enabled: bool,
    now: laravel::time::Timestamp,
) -> laravel::Result<()> {
    let stored = PlaylistRequestSetting::query()
        .filter(PlaylistRequestSetting::playlist_id.eq(playlist))
        .first()
        .await?;
    match stored {
        Some(stored) if stored.enabled == enabled && stored.user_id == server.user_id => {}
        Some(stored) => {
            PlaylistRequestSetting::query()
                .filter(PlaylistRequestSetting::id.eq(stored.id))
                .update_values(
                    Values::new()
                        .set("user_id", server.user_id)
                        .set("enabled", enabled)
                        .set("updated_at", now),
                )
                .await?;
        }
        None => {
            laravel::db::table("playlist_request_settings")
                .insert(
                    Values::new()
                        .set("playlist_id", playlist)
                        .set("user_id", server.user_id)
                        .set("enabled", enabled)
                        .set("created_at", now)
                        .set("updated_at", now),
                )
                .await?;
        }
    }
    Ok(())
}

/// Save the form.
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ServerForm>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    save(&user, Some(&server), input).await
}

/// Create the integration.
pub async fn store(user: Authenticated<User>, Valid(input): Valid<ServerForm>) -> laravel::Result<Redirect> {
    save(&user, None, input).await
}

/// What the form's connection buttons send.
#[laravel::input]
#[validate(anyone)]
pub struct ConnectionInput {
    #[serde(rename = "type")]
    kind: Option<String>,
    host: Option<String>,
    port: Option<Value>,
    ssl: Option<bool>,
    api_key: Option<String>,
    auth_method: Option<String>,
    server_username: Option<String>,
    server_password: Option<String>,
    webdav_username: Option<String>,
    webdav_password: Option<String>,
    webdav_base_path: Option<String>,
    skip_ssl_verify: Option<bool>,
    local_media_paths: Option<Value>,
    scan_recursive: Option<bool>,
    video_extensions: Option<Value>,
    selected_library_ids: Option<Vec<Value>>,
    manifest_url: Option<String>,
    aiostreams_selected_catalog_ids: Option<Vec<Value>>,
}

impl ConnectionInput {
    /// The form's connection (`(new MediaServerIntegration)->forceFill()`), the record's
    /// secrets standing in for blank ones.
    fn connection(&self, user: &User, server: Option<&MediaServerIntegration>, kind: &str) -> FormConnection {
        let port = match &self.port {
            Some(Value::Number(number)) => number.as_i64(),
            Some(Value::String(text)) => text.trim().parse().ok(),
            _ => None,
        };
        let stored = |value: &Option<String>, fallback: Option<&Option<String>>| {
            filled(value.clone()).or_else(|| fallback.and_then(Clone::clone))
        };
        FormConnection {
            id: server.map(|server| server.id),
            user_id: user.id,
            kind: kind.to_owned(),
            host: filled(self.host.clone()),
            port: port.map(|port| port as i32),
            ssl: self.ssl.unwrap_or(false),
            api_key: if kind == "webdav" {
                None
            } else {
                stored(&self.api_key, server.map(|server| &server.api_key))
            },
            auth_method: None,
            server_username: None,
            server_user_id: None,
            webdav_username: stored(&self.webdav_username, server.map(|server| &server.webdav_username)),
            webdav_password: stored(&self.webdav_password, server.map(|server| &server.webdav_password)),
            webdav_base_path: filled(self.webdav_base_path.clone()),
            skip_ssl_verify: self.skip_ssl_verify.unwrap_or(false),
            local_media_paths: Some(self.local_media_paths.clone().unwrap_or_else(|| json!([]))),
            scan_recursive: self.scan_recursive.unwrap_or(true),
            video_extensions: self.video_extensions.clone(),
            manifest_url: filled(self.manifest_url.clone()),
        }
    }
}

/// The type of the server a button tests: the record's, else the form's.
fn kind_of(server: Option<&MediaServerIntegration>, input: &ConnectionInput) -> laravel::Result<String> {
    match server {
        Some(server) => Ok(server.kind.clone()),
        None => input.kind.clone().or_abort(422),
    }
}

/// The discovered libraries into the form: their checkboxes, and the selection.
fn fill_libraries(libraries: &[Value], selected: Vec<String>) -> laravel::Result<()> {
    fill_form(BTreeMap::from([
        ("available_libraries".to_owned(), json!(libraries)),
        (
            "library_choices".to_owned(),
            json!(libraries.iter().map(library_choice).collect::<Vec<_>>()),
        ),
        ("selected_library_ids".to_owned(), json!(selected)),
    ]))
}

/// "Test Connection & Discover Libraries" (`getServerActions()`): the server's libraries,
/// keeping the picked ones it still has.
pub async fn test_discover(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionInput>,
) -> laravel::Result<Redirect> {
    let server = find_or_new(&user, &record).await?;
    let kind = kind_of(server.as_ref(), &input)?;
    let mut connection = input.connection(&user, server.as_ref(), &kind);

    if matches!(kind.as_str(), "emby" | "jellyfin") && input.auth_method.as_deref() == Some("user") {
        match resolve_user_login(
            &connection,
            input.server_username.as_deref(),
            input.server_password.as_deref(),
            server.as_ref(),
        )
        .await
        {
            UserLogin::Resolved {
                api_key,
                server_username,
                server_user_id,
            } => {
                connection.api_key = Some(api_key);
                connection.auth_method = Some("user".to_owned());
                connection.server_username = Some(server_username);
                connection.server_user_id = Some(server_user_id);
            }
            UserLogin::Failed(message) => return sign_in_failed(&message),
        }
    }
    // `array_filter($values, fn ($value) => empty($value) && ! is_bool($value))`
    if kind != "webdav"
        && (connection.host.is_none() || connection.port.is_none_or(|port| port == 0) || connection.api_key.is_none())
    {
        toast(
            "danger",
            "Validation Error",
            Some("Please fill in all required connection fields before testing the connection."),
        )?;
        return Ok(Redirect::back());
    }

    let timezone = timezone().await?;
    let result = server_sync::test_form_connection(&connection, &timezone).await?;
    if !result.success {
        toast("error", "Connection Failed", Some(&result.message))?;
        return Ok(Redirect::back());
    }
    let libraries = server_sync::fetch_form_libraries(&connection, &timezone).await?;
    let server_name = result.server_name.clone().unwrap_or_default();
    if libraries.is_empty() {
        fill_libraries(&[], Vec::new())?;
        toast(
            "warning",
            "Connected but No Libraries Found",
            Some(&format!(
                "Connected to {server_name}. No movie or TV show libraries were found."
            )),
        )?;
        return Ok(Redirect::back());
    }
    // `array_intersect()`, which compares as strings
    let ids: Vec<String> = libraries
        .iter()
        .map(|library| library.get("id").map(scalar).unwrap_or_default())
        .collect();
    let selected: Vec<String> = input
        .selected_library_ids
        .unwrap_or_default()
        .iter()
        .map(scalar)
        .filter(|id| ids.contains(id))
        .collect();
    fill_libraries(&libraries, selected)?;
    toast(
        "success",
        "Connection Successful",
        Some(&format!(
            "Connected to {server_name} (v{}). Found {} libraries.",
            result.version.clone().unwrap_or_default(),
            libraries.len()
        )),
    )?;
    Ok(Redirect::back())
}

/// "Test Connection" for WebDAV (`getWebDavTestAction()`).
pub async fn test_webdav(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionInput>,
) -> laravel::Result<Redirect> {
    let server = find_or_new(&user, &record).await?;
    let mut connection = input.connection(&user, server.as_ref(), "webdav");
    connection.local_media_paths = Some(json!([]));
    let result = server_sync::test_form_connection(&connection, &timezone().await?).await?;
    if result.success {
        toast("success", "Connection Successful", Some(&result.message))?;
    } else {
        toast("error", "Connection Failed", Some(&result.message))?;
    }
    Ok(Redirect::back())
}

/// "Scan & Discover Libraries" for local media and WebDAV (`getLocalActions()`): every path
/// found is picked.
pub async fn scan_local(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionInput>,
) -> laravel::Result<Redirect> {
    let server = find_or_new(&user, &record).await?;
    let kind = kind_of(server.as_ref(), &input)?;
    if input
        .local_media_paths
        .as_ref()
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        toast(
            "warning",
            "No Paths Configured",
            Some("Please add at least one media library path before scanning."),
        )?;
        return Ok(Redirect::back());
    }
    let mut connection = input.connection(&user, server.as_ref(), &kind);
    if kind != "webdav" {
        connection.host = None;
        connection.port = None;
        connection.ssl = false;
        connection.webdav_username = None;
        connection.webdav_password = None;
        connection.webdav_base_path = None;
        connection.skip_ssl_verify = false;
    }
    connection.api_key = None;
    let timezone = timezone().await?;
    let result = server_sync::test_form_connection(&connection, &timezone).await?;
    if !result.success {
        toast("error", "Path Validation Failed", Some(&result.message))?;
        return Ok(Redirect::back());
    }
    let libraries = server_sync::fetch_form_libraries(&connection, &timezone).await?;
    if libraries.is_empty() {
        fill_form(BTreeMap::from([
            ("available_libraries".to_owned(), json!([])),
            ("library_choices".to_owned(), json!([])),
        ]))?;
        toast(
            "warning",
            "No Media Found",
            Some("No video files were found in the configured paths."),
        )?;
        return Ok(Redirect::back());
    }
    let ids = libraries
        .iter()
        .map(|library| library.get("id").map(scalar).unwrap_or_default())
        .collect();
    fill_libraries(&libraries, ids)?;
    toast("success", "Scan Complete", Some(&result.message))?;
    Ok(Redirect::back())
}

/// "Test Connection & Fetch Catalogs" (`getAIOStreamsTestAction()`): the manifest's catalogs,
/// each new one picked, and stored on a saved integration too.
pub async fn test_aiostreams(
    user: Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionInput>,
) -> laravel::Result<Redirect> {
    let server = find_or_new(&user, &record).await?;
    let Some(manifest_url) = filled(input.manifest_url.clone()) else {
        toast(
            "danger",
            "Validation Error",
            Some("Please enter a manifest URL before testing the connection."),
        )?;
        return Ok(Redirect::back());
    };
    let (catalogs, message) = match server_sync::fetch_manifest(&manifest_url, user.id, &timezone().await?).await? {
        Ok(found) => found,
        Err(message) => {
            toast("error", "Connection Failed", Some(&message))?;
            return Ok(Redirect::back());
        }
    };
    // `array_values(array_unique(array_merge($existing, $new)))`
    let mut merged: Vec<String> = input
        .aiostreams_selected_catalog_ids
        .unwrap_or_default()
        .iter()
        .map(scalar)
        .collect();
    for key in catalogs.iter().map(catalog_key) {
        if !merged.contains(&key) {
            merged.push(key);
        }
    }
    if let Some(server) = &server {
        MediaServerIntegration::query()
            .filter(MediaServerIntegration::id.eq(server.id))
            .update_values(
                Values::new()
                    .set("aiostreams_catalogs", json!(catalogs))
                    .set("aiostreams_selected_catalog_ids", json!(merged))
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    fill_form(BTreeMap::from([
        ("aiostreams_catalogs".to_owned(), json!(catalogs)),
        (
            "catalog_choices".to_owned(),
            json!(catalogs.iter().map(catalog_choice).collect::<Vec<_>>()),
        ),
        ("aiostreams_selected_catalog_ids".to_owned(), json!(merged)),
    ]))?;
    toast("success", "Connection Successful", Some(&message))?;
    Ok(Redirect::back())
}
