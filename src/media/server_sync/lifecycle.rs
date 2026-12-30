//! `SyncMediaServer`'s own steps around the library sync: `handle()` (the integration marked
//! processing, its playlist set up and the options the sync reads built) and its finish
//! (`completed()` / `syncFailed()` / `failed()`: the statuses, the owner's notification and
//! the follow-up matching and metadata jobs).

use laravel::db::{self, Values, col};
use laravel::lang;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use super::library::{LibraryOptions, PathConfig, WebDavConnection};
use super::{AioStreamsOptions, Options, Outcome, PlexLibraries, Stats, local};
use crate::jobs::{MatchPlaylistMediaSources, RunFollowUps};
use crate::media::tmdb::scope::Scope;
use crate::models::{EmbyLibraryMapping, MediaServerSyncSettings, Playlist, User};
use crate::notifications::{Notification, existing_user};
use crate::playlist::follow_ups::{FollowUp, TmdbLookup};
use crate::proxy::media_server::Integration as ServerConnection;
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, network_guard, strings};

/// `MediaServerIntegration::getVideoExtensions()`'s defaults.
const VIDEO_EXTENSIONS: [&str; 14] = [
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpeg", "mpg", "ts", "m2ts", "mts", "vob",
];

async fn find(integration_id: i64) -> laravel::Result<Option<MediaServerSyncSettings>> {
    MediaServerSyncSettings::query()
        .filter(MediaServerSyncSettings::id.eq(integration_id))
        .first()
        .await
}

/// The options `MediaServerService::make()` builds its client from, for the UI's connection
/// test and library listing (no playlist). `Ok(Err)` is the message `make()` throws.
pub(super) async fn client_options(integration_id: i64) -> laravel::Result<Option<Result<Options, String>>> {
    let Some(integration) = find(integration_id).await? else {
        return Ok(None);
    };
    Ok(Some(options(&integration, None, None, String::new()).await))
}

/// The options for an integration the form describes (not saved yet, or being edited), with
/// its connection.
pub(super) async fn form_options(
    integration: &MediaServerSyncSettings,
    connection: ServerConnection,
) -> Result<Options, String> {
    options(integration, Some(connection), None, String::new()).await
}

fn stamp(now: Option<Timestamp>, timezone: &TimeZone) -> Timestamp {
    app_time::to_second(app_time::wall_clock(now.unwrap_or_else(app_time::instant), timezone))
}

/// `SyncMediaServer::handle()`: the integration marked processing and its playlist set up,
/// then the options the library sync reads. `None` when there is nothing to sync (the
/// integration is gone or disabled, or setting it up failed and was reported).
pub async fn start(integration_id: i64, batch_no: String, timezone: &TimeZone) -> laravel::Result<Option<Options>> {
    let Some(integration) = find(integration_id).await? else {
        tracing::error!(id = integration_id, "SyncMediaServer: Integration not found");
        return Ok(None);
    };
    if !integration.enabled {
        tracing::info!(id = integration_id, "SyncMediaServer: Integration is disabled");
        return Ok(None);
    }
    tracing::info!(
        integration_id,
        name = integration.name,
        kind = integration.kind,
        "SyncMediaServer: Starting sync"
    );

    // `$integration->update()`: only the changed columns, with `updated_at`
    let mut values = Values::new();
    let mut dirty = false;
    if integration.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    for (column, current) in [
        ("progress", integration.progress),
        ("movie_progress", integration.movie_progress),
        ("series_progress", integration.series_progress),
    ] {
        if current != 0 {
            values = values.set(column, 0);
            dirty = true;
        }
    }
    if dirty {
        db::table("media_server_integrations")
            .filter(col("id").eq(integration_id))
            .update(values.set("updated_at", stamp(None, timezone)))
            .await?;
    }

    let playlist = match ensure_playlist(&integration, timezone).await {
        Ok(playlist) => playlist,
        Err(error) => {
            fail_start(&integration, None, error.to_string(), timezone).await?;
            return Ok(None);
        }
    };
    match options(&integration, None, Some(&playlist), batch_no).await {
        Ok(options) => Ok(Some(options)),
        Err(message) => {
            fail_start(&integration, Some(&playlist), message, timezone).await?;
            Ok(None)
        }
    }
}

/// The `catch` of `handle()`: the error joins the stats, then `syncFailed()`.
async fn fail_start(
    integration: &MediaServerSyncSettings,
    playlist: Option<&Playlist>,
    message: String,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let stats = Stats {
        errors: vec![message.clone()],
        ..Stats::default()
    };
    sync_failed(integration, playlist, &stats, &message, None, timezone).await
}

/// `getOrCreatePlaylist()` for an integration by id (the AIOStreams library add), `None` when
/// the integration is gone.
pub(crate) async fn integration_playlist_id(integration_id: i64, timezone: &TimeZone) -> laravel::Result<Option<i64>> {
    match find(integration_id).await? {
        Some(integration) => Ok(Some(ensure_playlist(&integration, timezone).await?.id)),
        None => Ok(None),
    }
}

/// `getOrCreatePlaylist()`: the integration's playlist, else a new one (created quietly) that
/// the integration then points at.
async fn ensure_playlist(integration: &MediaServerSyncSettings, timezone: &TimeZone) -> laravel::Result<Playlist> {
    if let Some(playlist_id) = integration.playlist_id
        && let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?
    {
        return Ok(playlist);
    }
    let source_type = match integration.kind.as_str() {
        "emby" => "emby",
        "jellyfin" => "jellyfin",
        "plex" => "plex",
        "local" | "webdav" => "local_media",
        "aiostreams" => "aiostreams",
        _ => "m3u",
    };
    let url = if uses_local_path_config(integration) {
        format!("local://{}", integration.name)
    } else {
        connection_base_url(integration)
    };
    let now = stamp(None, timezone);
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("uuid", strings::ordered_uuid(app_time::instant()))
                .set("name", integration.name.as_str())
                .set("url", url)
                .set("user_id", integration.user_id)
                .set("source_type", source_type)
                .set("status", "processing")
                .set("auto_sync", false)
                .set("user_agent", "M3U-Editor-MediaServer-Sync/1.0")
                .set("id_channel_by", "stream_id")
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    db::table("media_server_integrations")
        .filter(col("id").eq(integration.id))
        .update(Values::new().set("playlist_id", playlist_id).set("updated_at", now))
        .await?;
    Playlist::query()
        .filter(Playlist::id.eq(playlist_id))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("the media server playlist was not created"))
}

fn uses_local_path_config(integration: &MediaServerSyncSettings) -> bool {
    matches!(integration.kind.as_str(), "local" | "webdav")
}

/// The `base_url` accessor.
fn connection_base_url(integration: &MediaServerSyncSettings) -> String {
    let protocol = if integration.ssl { "https" } else { "http" };
    let host = integration.host.clone().unwrap_or_default();
    let host = if host.contains(':') {
        format!("[{}]", host.trim_matches(['[', ']']))
    } else {
        host
    };
    let port = integration.port.map(|port| port.to_string()).unwrap_or_default();
    format!("{protocol}://{host}:{port}")
}

/// An `array` cast column `?? []`, as a list (`array_values()`).
fn list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(items)) => items.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `hasLibrarySelection()`: a selection counts while one of its ids is still a known library.
fn has_library_selection(integration: &MediaServerSyncSettings) -> bool {
    let selected = list(integration.selected_library_ids.as_ref());
    let available = list(integration.available_libraries.as_ref());
    !selected.is_empty()
        && !available.is_empty()
        && available.iter().any(|library| {
            let id = library.get("id").cloned().unwrap_or(Value::Null);
            selected.iter().any(|selected| php::loose_eq(&id, selected))
        })
}

/// `getSelectedLibraryIdsForType()`: the selected libraries of a type (or mixed).
fn selected_library_ids_for(integration: &MediaServerSyncSettings, kind: &str) -> Vec<Value> {
    if !has_library_selection(integration) {
        return Vec::new();
    }
    let selected = list(integration.selected_library_ids.as_ref());
    list(integration.available_libraries.as_ref())
        .into_iter()
        .filter(|library| {
            let library_kind = library.get("type").and_then(Value::as_str);
            let id = library.get("id").cloned().unwrap_or(Value::Null);
            (library_kind == Some(kind) || library_kind == Some("mixed"))
                && selected.iter().any(|selected| php::loose_eq(&id, selected))
        })
        .map(|library| library.get("id").cloned().unwrap_or(Value::Null))
        .collect()
}

/// `getImportLibraryIdsForType()`: null to import the whole server, else the libraries of a
/// type to import, never one managed publishing generated.
async fn import_library_ids(integration: &MediaServerSyncSettings, kind: &str) -> laravel::Result<Option<Vec<String>>> {
    let mappings = EmbyLibraryMapping::query()
        .filter(
            EmbyLibraryMapping::media_server_integration_id.eq(integration.id)
                & EmbyLibraryMapping::collection_type.eq(kind)
                & EmbyLibraryMapping::enabled.eq(true)
                & (EmbyLibraryMapping::target_library_id.is_not_null() | EmbyLibraryMapping::is_managed.eq(true)),
        )
        .get()
        .await?;
    let requires_filtered_import = !mappings.is_empty();
    let managed: Vec<String> = mappings
        .into_iter()
        .filter_map(|mapping| mapping.target_library_id)
        .collect();

    // With a library selection, only the selected libraries of this type are imported, and
    // none at all when the user picked no library of this type (`array_diff()` compares
    // strings)
    if has_library_selection(integration) {
        return Ok(Some(
            selected_library_ids_for(integration, kind)
                .iter()
                .map(php::to_string)
                .filter(|id| !managed.contains(id))
                .collect(),
        ));
    }
    if !requires_filtered_import {
        return Ok(None);
    }
    Ok(Some(
        list(integration.available_libraries.as_ref())
            .into_iter()
            .filter(|library| {
                library.get("type").and_then(Value::as_str) == Some(kind)
                    && !library
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| managed.iter().any(|managed| managed == id))
            })
            .filter_map(|library| library.get("id").filter(|id| php::truthy(id)).map(php::to_string))
            .collect(),
    ))
}

/// `rustLibraryOptions()`.
fn library_options(integration: &MediaServerSyncSettings) -> LibraryOptions {
    let paths = list(integration.local_media_paths.as_ref())
        .iter()
        .map(|path| PathConfig {
            path: path
                .get("path")
                .filter(|value| !value.is_null())
                .map(php::to_string)
                .unwrap_or_default(),
            name: path.get("name").filter(|value| !value.is_null()).map(php::to_string),
            kind: path
                .get("type")
                .filter(|value| !value.is_null())
                .map(php::to_string)
                .unwrap_or_default(),
        })
        .collect();
    let video_extensions = match integration.video_extensions.as_ref().filter(|value| !value.is_null()) {
        Some(extensions) => list(Some(extensions)).iter().map(php::to_string).collect(),
        None => VIDEO_EXTENSIONS
            .iter()
            .map(|extension| (*extension).to_owned())
            .collect(),
    };
    LibraryOptions {
        paths,
        video_extensions,
        scan_recursive: integration.scan_recursive,
        use_torrent_parser: integration.use_torrent_parser,
        webdav: None,
    }
}

/// `WebDavMediaService::getBaseUrl()`: the port only when it isn't 80 or 443, then the base
/// path.
fn webdav_base_url(integration: &MediaServerSyncSettings) -> String {
    let protocol = if integration.ssl { "https" } else { "http" };
    let mut url = format!("{protocol}://{}", integration.host.as_deref().unwrap_or(""));
    if let Some(port) = integration.port.filter(|port| ![0, 80, 443].contains(port)) {
        url.push_str(&format!(":{port}"));
    }
    let base_path = integration.webdav_base_path.as_deref().unwrap_or("").trim_matches('/');
    if !base_path.is_empty() {
        url.push('/');
        url.push_str(base_path);
    }
    url
}

/// `filled()` for an optional string.
fn filled(value: Option<&str>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty()).map(str::to_owned)
}

/// `rustOptions()`, with each service's `rustClientOptions()`. `Err` is the message
/// `MediaServerService::make()` throws for a type it doesn't sync.
async fn options(
    integration: &MediaServerSyncSettings,
    connection: Option<ServerConnection>,
    playlist: Option<&Playlist>,
    batch_no: String,
) -> Result<Options, String> {
    let settings = GeneralSettings::load().await.map_err(|error| error.to_string())?;
    let kind = integration.kind.as_str();
    let mut options = Options {
        integration_id: integration.id,
        kind: integration.kind.clone(),
        playlist_id: playlist.map_or(0, |playlist| playlist.id),
        playlist_user_id: playlist.and_then(|playlist| playlist.user_id).unwrap_or_default(),
        user_id: Some(integration.user_id),
        reach_private: network_guard::servers_reach_private(Some(integration.user_id)).await,
        name: integration.name.clone(),
        uses_user_login: false,
        selected_library_ids: list(integration.selected_library_ids.as_ref()),
        available_libraries: list(integration.available_libraries.as_ref()),
        aiostreams: (kind == "aiostreams").then(|| AioStreamsOptions {
            manifest_url: integration.manifest_url.clone(),
            enable_all_catalogs: integration.aiostreams_enable_all_catalogs,
            selected_catalog_ids: list(integration.aiostreams_selected_catalog_ids.as_ref()),
            rate_limit: settings
                .value("aiostreams_rate_limit")
                .filter(|limit| !limit.is_null())
                .map_or(20, php::int),
        }),
        base_url: String::new(),
        headers: Vec::new(),
        request_timeout: 0,
        scoped_user_id: None,
        server_user_id: None,
        genre_handling: Some(integration.genre_handling.clone()),
        import_movies: integration.import_movies,
        import_series: integration.import_series,
        movie_library_ids: import_library_ids(integration, "movies")
            .await
            .map_err(|error| error.to_string())?,
        series_library_ids: import_library_ids(integration, "tvshows")
            .await
            .map_err(|error| error.to_string())?,
        uses_local_path_config: uses_local_path_config(integration),
        plex_libraries: None,
        library: None,
        batch_no,
        proxy_base_url: proxy_base_url(&settings),
        url_version: crate::config::editor().media_server_url_version(),
        stats: Stats::default(),
        now: None,
    };
    match kind {
        "emby" | "jellyfin" | "plex" => {
            // The service's `string $apiKey` property refuses a missing key
            let service = if kind == "plex" {
                "PlexService"
            } else {
                "EmbyJellyfinService"
            };
            if integration.api_key.is_none() {
                return Err(format!(
                    "Cannot assign null to property App\\Services\\{service}::$apiKey of type string"
                ));
            }
            let connection = match connection {
                Some(connection) => connection,
                None => ServerConnection::query()
                    .filter(ServerConnection::id.eq(integration.id))
                    .first()
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "the media server integration is gone".to_owned())?,
            };
            options.base_url = connection.base_url();
            options.request_timeout = ServerConnection::request_timeout();
            if kind == "plex" {
                options.headers = vec![("X-Plex-Token".into(), connection.api_key.clone().unwrap_or_default())];
                options.plex_libraries = has_library_selection(integration).then(|| PlexLibraries {
                    movies: selected_library_ids_for(integration, "movies")
                        .iter()
                        .map(php::to_string)
                        .collect(),
                    tvshows: selected_library_ids_for(integration, "tvshows")
                        .iter()
                        .map(php::to_string)
                        .collect(),
                });
            } else {
                options.uses_user_login = connection.uses_user_login();
                options.headers = connection.auth_headers();
                let server_user_id = filled(connection.server_user_id.as_deref());
                options.scoped_user_id = server_user_id.clone().filter(|_| connection.uses_user_login());
                options.server_user_id = connection.server_user_id.clone().filter(|id| !strings::falsy(id));
            }
        }
        // Its folders are this server's own, where anyone else's could hold any file
        "local" => {
            if !User::reads_local_paths(integration.user_id)
                .await
                .map_err(|error| error.to_string())?
            {
                return Err(lang::get!(
                    "Only an admin's Local Media can read folders on this server."
                ));
            }
            options.library = Some(library_options(integration));
        }
        "webdav" => {
            options.library = Some(LibraryOptions {
                webdav: Some(WebDavConnection {
                    base_url: webdav_base_url(integration),
                    username: filled(integration.webdav_username.as_deref()),
                    password: filled(integration.webdav_password.as_deref()),
                    verify_tls: integration.ssl && !integration.skip_ssl_verify,
                    request_timeout: ServerConnection::request_timeout(),
                }),
                ..library_options(integration)
            });
        }
        "aiostreams" => {}
        other => return Err(format!("Unsupported media server type: {other}")),
    }
    let url = match kind {
        "webdav" => webdav_base_url(integration),
        "aiostreams" => integration.manifest_url.clone().unwrap_or_default(),
        _ => options.base_url.clone(),
    };
    if !url.is_empty() {
        network_guard::check_server_url(&url, options.reach_private).await?;
    }
    Ok(options)
}

/// `ProxyFacade::getBaseUrl()` outside a request: a valid override without its trailing
/// slash, else `url('')` (the console root).
pub(crate) fn proxy_base_url(settings: &GeneralSettings) -> String {
    match crate::playlist::output::m3u::url_override(settings) {
        Some(url) if crate::support::php_url::is_valid(&url) => url.trim_end_matches('/').to_owned(),
        _ => crate::support::url::console_root(),
    }
}

/// `finishFromRust()`: a sync the worker ran, finished from its outcome.
pub async fn finish(options: &Options, outcome: &Outcome, timezone: &TimeZone) -> laravel::Result<()> {
    // AIOStreams: the worker stored the manifest and finished the sync itself
    if outcome.connected {
        return Ok(());
    }
    // `ChannelObserver::updated()` on the channels the sync re-enabled
    if outcome.enabled_changed {
        crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_observer").await?;
    }
    let integration = find(options.integration_id).await?;
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(options.playlist_id))
        .first()
        .await?;
    let (Some(integration), Some(playlist), false) = (&integration, playlist, outcome.target_deleted) else {
        tracing::info!(
            integration_id = options.integration_id,
            name = integration.as_ref().map(|integration| integration.name.as_str()),
            "SyncMediaServer: Integration or playlist deleted during sync, stopping"
        );
        return Ok(());
    };
    let now = options.now.as_deref().and_then(|now| now.parse::<Timestamp>().ok());
    if let Some(error) = &outcome.error {
        return sync_failed(integration, Some(&playlist), &outcome.stats, error, now, timezone).await;
    }
    completed(integration, &playlist, options, outcome, now, timezone).await
}

/// `completed()`: the statuses, the owner's notification, then the follow-up jobs.
async fn completed(
    integration: &MediaServerSyncSettings,
    playlist: &Playlist,
    options: &Options,
    outcome: &Outcome,
    now: Option<Timestamp>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let stats = &outcome.stats;
    let stamp = stamp(now, timezone);
    db::table("media_server_integrations")
        .filter(col("id").eq(integration.id))
        .update(
            Values::new()
                .set("status", "completed")
                .set("progress", 100)
                .set("movie_progress", 100)
                .set("series_progress", 100)
                .set("last_synced_at", stamp)
                .set("sync_stats", json!(stats))
                .set("updated_at", stamp),
        )
        .await?;
    db::table("playlists")
        .filter(col("id").eq(playlist.id))
        .update(
            Values::new()
                .set("status", "completed")
                .set("processing", json!([]))
                .set("synced", stamp)
                .set("updated_at", stamp),
        )
        .await?;
    crate::playlist::profiles::playlist_updated(playlist.id).await?;

    let mut body = format!(
        "Synced {} movies and {} series from {}",
        stats.movies_synced, stats.series_synced, integration.name
    );
    if integration.kind == "local"
        && stats.series_synced == 0
        && let Some(library) = &options.library
    {
        let warnings = local::series_path_warnings(library);
        if !warnings.is_empty() {
            body.push_str(". Warning: ");
            body.push_str(&warnings.join(" "));
        }
    }
    if !outcome.unlisted.is_empty() {
        body.push_str(&format!(
            ". Warning: some folders couldn't be read, so nothing of their type was removed. {}",
            outcome.unlisted.join("; ")
        ));
    }
    if let Some(user_id) = existing_user(Some(integration.user_id)).await? {
        Notification::success()
            .title("Media Server Sync Complete")
            .body(body)
            .send_to(user_id)
            .await?;
    }
    tracing::info!(integration_id = integration.id, "SyncMediaServer: Sync completed");

    // Re-match provider playlists that prefer media server sources (Emby/Jellyfin/Plex only;
    // local ids arrive later through the TMDB lookup, which carries the matching)
    if !uses_local_path_config(integration) {
        dispatch_source_matching(integration, timezone).await?;
    }
    dispatch_metadata_lookup(integration, playlist, stats, timezone).await
}

/// `dispatchMetadataLookup()`: a local-style integration's TMDB lookup, when it fetches
/// metadata, TMDB is configured and the sync brought items; otherwise the matching runs on the
/// ids a previous lookup filled.
async fn dispatch_metadata_lookup(
    integration: &MediaServerSyncSettings,
    playlist: &Playlist,
    stats: &Stats,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    if !uses_local_path_config(integration) {
        return Ok(());
    }
    if !integration.auto_fetch_metadata {
        tracing::debug!(
            integration_id = integration.id,
            "SyncMediaServer: Skipping metadata lookup (auto_fetch_metadata disabled)"
        );
        return dispatch_source_matching(integration, timezone).await;
    }
    let configured = GeneralSettings::load()
        .await?
        .string("tmdb_api_key")
        .is_some_and(|key| !strings::falsy(&key));
    if !configured {
        tracing::info!(
            integration_id = integration.id,
            "SyncMediaServer: Skipping metadata lookup (TMDB API key not configured)"
        );
        if let Some(user_id) = existing_user(Some(integration.user_id)).await? {
            Notification::warning()
                .title("Metadata Lookup Skipped")
                .body("TMDB API key is not configured. Add your API key in Settings to enable automatic metadata lookup for local media.")
                .send_to(user_id)
                .await?;
        }
        return dispatch_source_matching(integration, timezone).await;
    }
    if stats.movies_synced + stats.series_synced == 0 {
        tracing::debug!(
            integration_id = integration.id,
            "SyncMediaServer: Skipping metadata lookup (no items synced)"
        );
        return dispatch_source_matching(integration, timezone).await;
    }
    tracing::info!(
        integration_id = integration.id,
        playlist_id = playlist.id,
        movies_synced = stats.movies_synced,
        series_synced = stats.series_synced,
        "SyncMediaServer: Dispatching TMDB metadata lookup for local-style media"
    );
    // Ids only exist after the lookup completes, so a rebuild per provider playlist that
    // prefers media server sources follows it
    let mut steps = vec![FollowUp::TmdbLookup(TmdbLookup {
        scope: Scope {
            vod_playlist_id: (stats.movies_synced > 0).then_some(playlist.id),
            series_playlist_id: (stats.series_synced > 0).then_some(playlist.id),
            ..Scope::default()
        },
        user_id: Some(integration.user_id),
        ..TmdbLookup::default()
    })];
    for playlist_id in source_matching_playlist_ids(integration).await? {
        steps.push(FollowUp::MatchSources { playlist_id });
    }
    RunFollowUps { steps }.dispatch().await?;
    Ok(())
}

/// `dispatchSourceMatching()`: an ad-hoc source match rebuild for each provider playlist.
async fn dispatch_source_matching(integration: &MediaServerSyncSettings, timezone: &TimeZone) -> laravel::Result<()> {
    for playlist_id in source_matching_playlist_ids(integration).await? {
        MatchPlaylistMediaSources {
            playlist_id,
            timezone: timezone.iana_name().map(str::to_owned),
            context: json!({"sync_run_id": null}),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `sourceMatchingPlaylistIds()`: the owner's playlists that use matches,
/// never the integration's own playlist.
async fn source_matching_playlist_ids(integration: &MediaServerSyncSettings) -> laravel::Result<Vec<i64>> {
    // `where('id', '!=', null)` matches nothing, as SQL's `id <> null` does
    let Some(own_playlist) = integration.playlist_id else {
        return Ok(Vec::new());
    };
    Ok(Playlist::query()
        .filter(
            Playlist::user_id.eq(integration.user_id)
                & crate::media::source_match::matching_playlists()
                & Playlist::id.ne(own_playlist),
        )
        .order_by(Playlist::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| playlist.id)
        .collect())
}

/// `syncFailed()`: the statuses with the errors so far, and the owner's notification.
async fn sync_failed(
    integration: &MediaServerSyncSettings,
    playlist: Option<&Playlist>,
    stats: &Stats,
    message: &str,
    now: Option<Timestamp>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let stamp = stamp(now, timezone);
    db::table("media_server_integrations")
        .filter(col("id").eq(integration.id))
        .update(
            Values::new()
                .set("status", "failed")
                .set("sync_stats", json!(stats))
                .set("updated_at", stamp),
        )
        .await?;
    if let Some(playlist) = playlist {
        // `$playlist->update()`: written (and its observers run) only when something changed
        let processing_empty = playlist
            .processing
            .as_ref()
            .is_some_and(|processing| processing.as_array().is_some_and(Vec::is_empty));
        if playlist.status != "failed" || !processing_empty || playlist.errors.as_deref() != Some(message) {
            db::table("playlists")
                .filter(col("id").eq(playlist.id))
                .update(
                    Values::new()
                        .set("status", "failed")
                        .set("processing", json!([]))
                        .set("errors", message)
                        .set("updated_at", stamp),
                )
                .await?;
            crate::playlist::profiles::playlist_updated(playlist.id).await?;
        }
    }
    if let Some(user_id) = existing_user(Some(integration.user_id)).await? {
        Notification::danger()
            .title("Media Server Sync Failed")
            .body(format!("Failed to sync {}: {message}", integration.name))
            .send_to(user_id)
            .await?;
    }
    tracing::error!(
        integration_id = integration.id,
        error = message,
        "SyncMediaServer: Sync failed"
    );
    Ok(())
}

/// `failed()`: the job itself failed (not a sync error it reported).
pub async fn job_failed(integration_id: i64, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    if let Some(integration) = find(integration_id).await? {
        let mut values = Values::new();
        let mut dirty = false;
        if integration.status != "failed" {
            values = values.set("status", "failed");
            dirty = true;
        }
        for (column, current) in [
            ("progress", integration.progress),
            ("movie_progress", integration.movie_progress),
            ("series_progress", integration.series_progress),
        ] {
            if current != 0 {
                values = values.set(column, 0);
                dirty = true;
            }
        }
        if dirty {
            db::table("media_server_integrations")
                .filter(col("id").eq(integration_id))
                .update(values.set("updated_at", stamp(None, timezone)))
                .await?;
        }
        if let Some(user_id) = existing_user(Some(integration.user_id)).await? {
            Notification::danger()
                .title("Media Server Sync Failed")
                .body(format!(
                    "Sync job for {} failed unexpectedly: {message}",
                    integration.name
                ))
                .send_to(user_id)
                .await?;
        }
    }
    tracing::error!(
        integration_id,
        error = message,
        "SyncMediaServer: Job failed unexpectedly"
    );
    Ok(())
}
