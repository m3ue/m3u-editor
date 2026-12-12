//! The services' `testConnection()` and `fetchLibraries()`, for the UI's Test Connection and
//! Refresh Libraries (`MediaServerService::make($record)`), over the sync's client.

use std::path::Path;

use laravel::model::update;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use super::library::basename;
use super::preflight::AioManifest;
use super::{Options, Sync, lifecycle, list, local};
use crate::models::{MediaServerConnection, MediaServerIntegration};
use crate::support::{hash, json, strings};

/// What `testConnection()` answers. AIOStreams' names no server (its message names the addon).
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionTest {
    pub success: bool,
    pub message: String,
    pub server_name: Option<String>,
    pub version: Option<String>,
}

impl ConnectionTest {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            server_name: None,
            version: None,
        }
    }

    fn connected(message: impl Into<String>, server_name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
            server_name: Some(server_name.into()),
            version: Some(version.into()),
        }
    }
}

/// `$data[$key] ?? 'Unknown'`, as PHP prints it.
fn or_unknown(value: Option<&Value>) -> String {
    value
        .filter(|value| !value.is_null())
        .map_or_else(|| "Unknown".to_owned(), json::to_string)
}

/// The integration's client options. `Err` is what `MediaServerService::make()` throws (or
/// the integration is gone).
async fn client_options(integration_id: i64) -> laravel::Result<Result<Options, String>> {
    Ok(lifecycle::client_options(integration_id)
        .await?
        .unwrap_or_else(|| Err("Media server not found.".to_owned())))
}

/// `testConnection()`. AIOStreams' also stores the manifest's catalogs (the action's
/// `$record->update()` saves what the service set on the record).
pub async fn test_connection(integration_id: i64, timezone: &TimeZone) -> laravel::Result<ConnectionTest> {
    let options = match client_options(integration_id).await? {
        Ok(options) => options,
        Err(message) => return Ok(ConnectionTest::failed(message)),
    };
    let client = Sync::client(&options, timezone);
    Ok(match options.kind.as_str() {
        "plex" => match client.probe("/").await {
            Ok(data) => ConnectionTest::connected(
                "Connection successful",
                or_unknown(data.pointer("/MediaContainer/friendlyName")),
                or_unknown(data.pointer("/MediaContainer/version")),
            ),
            Err(message) => ConnectionTest::failed(message),
        },
        "local" => local_test(&options),
        "webdav" => client.webdav_test().await,
        "aiostreams" => match client.aiostreams_manifest().await {
            Ok(manifest) => {
                store_manifest(integration_id, &manifest).await?;
                ConnectionTest {
                    success: true,
                    message: manifest.message,
                    server_name: None,
                    version: None,
                }
            }
            Err(error) => ConnectionTest::failed(error.to_string()),
        },
        _ => match client.probe("/System/Info/Public").await {
            Ok(data) => ConnectionTest::connected(
                "Connection successful",
                or_unknown(data.get("ServerName")),
                or_unknown(data.get("Version")),
            ),
            Err(message) => ConnectionTest::failed(message),
        },
    })
}

/// The manifest's catalogs, logo and id prefixes, and the selected catalogs it still has.
async fn store_manifest(integration_id: i64, manifest: &AioManifest) -> laravel::Result<()> {
    let integration = MediaServerConnection::query().filter(MediaServerConnection::id.eq(integration_id));
    update!(integration {
        aiostreams_catalogs: Some(Value::Array(manifest.catalogs.clone())),
        aiostreams_logo: manifest.logo.clone(),
        aiostreams_meta_id_prefixes: Some(json!(manifest.prefixes)),
    })
    .await?;
    if let Some(selected) = &manifest.selected {
        let integration = MediaServerConnection::query().filter(MediaServerConnection::id.eq(integration_id));
        update!(integration {
            aiostreams_selected_catalog_ids: Some(Value::Array(selected.clone())),
        })
        .await?;
    }
    Ok(())
}

/// `LocalMediaService::testConnection()`: the readable folders and their video files.
fn local_test(options: &Options) -> ConnectionTest {
    let Some(library) = options.library.as_ref().filter(|library| !library.paths.is_empty()) else {
        return ConnectionTest::failed("No media paths configured. Please add at least one media library path.");
    };
    let mut valid = 0;
    let mut files = 0;
    let mut errors = Vec::new();
    for config in library.paths.iter().filter(|config| !strings::falsy(&config.path)) {
        let path = Path::new(&config.path);
        if !path.exists() {
            errors.push(format!("Path not found: {}", config.path));
        } else if !path.is_dir() {
            errors.push(format!("Not a directory: {}", config.path));
        } else if std::fs::read_dir(path).is_err() {
            errors.push(format!("Path not readable: {}", config.path));
        } else {
            valid += 1;
            files += local::video_files(library, &config.path, library.scan_recursive).len();
        }
    }
    if valid == 0 {
        return ConnectionTest::failed(format!("No valid paths found. {}", errors.join(" ")));
    }
    let warnings = local::series_path_warnings(library);
    let mut message = format!("Found {valid} valid path(s) with {files} video file(s)");
    if !errors.is_empty() {
        message.push_str(&format!(". Warnings: {}", errors.join("; ")));
    }
    if !warnings.is_empty() {
        message.push_str(&format!(". {}", warnings.join(" ")));
    }
    ConnectionTest::connected(message, "Local Media", "1.0")
}

impl Sync<'_> {
    /// `WebDavMediaService::testConnection()`: the server's root, then each library path.
    async fn webdav_test(&self) -> ConnectionTest {
        let (library, connection) = self.webdav();
        let base_url = connection.base_url.clone();
        if let Err(error) = self.webdav_propfind(format!("{base_url}/")).await {
            return ConnectionTest::failed(format!("Cannot reach WebDAV server at {base_url}: {error}"));
        }
        let configured: Vec<&str> = library
            .paths
            .iter()
            .map(|config| config.path.as_str())
            .filter(|path| !strings::falsy(path))
            .collect();
        if configured.is_empty() {
            return ConnectionTest::connected(
                format!("Connected to WebDAV server at {base_url}."),
                "WebDAV Media",
                "1.0",
            );
        }
        let mut valid = 0;
        let mut errors = Vec::new();
        for path in configured {
            let url = format!("{}/{}", base_url.trim_end_matches('/'), path.trim_start_matches('/'));
            match self.webdav_propfind(url).await {
                Ok(()) => valid += 1,
                Err(error) => errors.push(format!("Path '{path}': {error}")),
            }
        }
        if valid == 0 {
            return ConnectionTest::failed(format!(
                "Server reachable but no library paths are accessible. {}",
                errors.join("; ")
            ));
        }
        let mut message = format!("Connected - {valid} path(s) accessible");
        if !errors.is_empty() {
            message.push_str(&format!(". Warnings: {}", errors.join("; ")));
        }
        ConnectionTest::connected(message, "WebDAV Media", "1.0")
    }
}

/// A library entry, as the services list them.
fn library(id: Value, name: Value, kind: &str, item_count: Value) -> Value {
    json!({"id": id, "name": name, "type": kind, "item_count": item_count})
}

/// `$library['CollectionType']` as Emby's types: movies, tvshows, else mixed.
fn collection_type(library: &Value) -> &'static str {
    match library.get("CollectionType").and_then(Value::as_str) {
        Some("movies") => "movies",
        Some("tvshows") => "tvshows",
        _ => "mixed",
    }
}

/// `$value ?? $default`.
fn or(value: Option<&Value>, default: Value) -> Value {
    value.filter(|value| !value.is_null()).cloned().unwrap_or(default)
}

/// `fetchLibraries()`: the server's movie and TV libraries (Emby's mixed ones too), a local or
/// WebDAV integration's folders, or AIOStreams' catalogs. None when the server can't list them.
pub async fn fetch_libraries(integration_id: i64, timezone: &TimeZone) -> laravel::Result<Vec<Value>> {
    let options = match client_options(integration_id).await? {
        Ok(options) => options,
        Err(message) => {
            tracing::error!(integration_id, %message, "MediaServerService: Error fetching libraries");
            return Ok(Vec::new());
        }
    };
    let mut client = Sync::client(&options, timezone);
    Ok(match options.kind.as_str() {
        "aiostreams" => {
            let catalogs = MediaServerIntegration::query()
                .find(integration_id)
                .await?
                .and_then(|integration| integration.aiostreams_catalogs)
                .map(|catalogs| catalogs.0);
            list(catalogs.as_ref())
                .into_iter()
                .map(|catalog| {
                    library(
                        or(catalog.get("id"), Value::Null),
                        or(catalog.get("name"), Value::Null),
                        catalog.get("type").and_then(Value::as_str).unwrap_or_default(),
                        json!(0),
                    )
                })
                .collect()
        }
        "local" | "webdav" => client.folder_libraries().await,
        "plex" => match client.get("/library/sections", &[]).await {
            Ok(data) => list(data.pointer("/MediaContainer/Directory"))
                .into_iter()
                .filter(|library| {
                    library
                        .get("type")
                        .is_some_and(|kind| kind == "movie" || kind == "show")
                })
                .map(|section| {
                    let kind = if section["type"] == "movie" {
                        "movies"
                    } else {
                        "tvshows"
                    };
                    let mut entry = library(
                        or(section.get("key"), json!("")),
                        or(section.get("title"), json!("Unknown Library")),
                        kind,
                        json!(0),
                    );
                    entry["path"] = or(section.pointer("/Location/0/path"), json!(""));
                    entry
                })
                .collect(),
            Err(error) => {
                tracing::error!(integration_id, %error, "PlexService: Error fetching libraries");
                Vec::new()
            }
        },
        _ if options.uses_user_login => {
            let user_id = client.user_id().await;
            match client.get(&format!("/Users/{user_id}/Views"), &[]).await {
                Ok(data) => list(data.get("Items"))
                    .into_iter()
                    .filter(|view| {
                        !matches!(
                            view.get("CollectionType").and_then(Value::as_str),
                            Some("playlists" | "boxsets" | "livetv" | "channels")
                        )
                    })
                    .map(|view| {
                        let mut entry = library(
                            or(view.get("Id"), json!("")),
                            or(view.get("Name"), json!("Unknown Library")),
                            collection_type(&view),
                            or(view.get("ChildCount"), json!(0)),
                        );
                        entry["paths"] = json!([]);
                        entry["path"] = json!("");
                        entry
                    })
                    .collect(),
                Err(error) => {
                    tracing::error!(integration_id, %error, "EmbyJellyfinService: Error fetching user libraries");
                    Vec::new()
                }
            }
        }
        _ => match client.get("/Library/VirtualFolders", &[]).await {
            Ok(data) => list(Some(&data))
                .into_iter()
                .map(|folder| {
                    // `Locations`, else the one `Path`
                    let locations: Vec<Value> = match folder.get("Locations") {
                        Some(Value::Array(locations)) => locations.clone(),
                        Some(Value::Object(locations)) => locations.values().cloned().collect(),
                        _ => folder
                            .get("Path")
                            .filter(|path| json::truthy(path))
                            .cloned()
                            .into_iter()
                            .collect(),
                    };
                    let path = locations.iter().map(json::to_string).collect::<Vec<_>>().join(", ");
                    let id = folder
                        .get("ItemId")
                        .filter(|id| !id.is_null())
                        .or(folder.get("Id"))
                        .filter(|id| !id.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!(""));
                    let mut entry = library(
                        id,
                        or(folder.get("Name"), json!("Unknown Library")),
                        collection_type(&folder),
                        or(folder.get("ChildCount"), json!(0)),
                    );
                    entry["paths"] = Value::Array(locations);
                    entry["path"] = json!(path);
                    entry
                })
                .collect(),
            Err(error) => {
                tracing::error!(integration_id, %error, "EmbyJellyfinService: Error fetching libraries");
                Vec::new()
            }
        },
    })
}

impl Sync<'_> {
    /// The local and WebDAV `fetchLibraries()`: each configured folder (a local one that
    /// exists) with its video files (WebDAV: the folder's entries, one level deep).
    async fn folder_libraries(&self) -> Vec<Value> {
        let Some(options) = self.options.library.as_ref() else {
            return Vec::new();
        };
        let webdav = self.options.kind == "webdav";
        let mut libraries = Vec::new();
        for (index, config) in options.paths.iter().enumerate() {
            let path = config.path.as_str();
            if strings::falsy(path) || (!webdav && !Path::new(path).exists()) {
                continue;
            }
            // `$pathConfig['name'] ?? basename($path) ?: "Library {$index}"`
            let name = config.name.clone().unwrap_or_else(|| basename(path).to_owned());
            let name = if strings::falsy(&name) {
                format!("Library {index}")
            } else {
                name
            };
            let kind = if config.kind.is_empty() {
                "movies"
            } else {
                config.kind.as_str()
            };
            let count = if webdav {
                self.webdav_list(path).await.len()
            } else {
                local::video_files(options, path, options.scan_recursive).len()
            };
            let mut entry = library(json!(hash::md5(path)), json!(name), kind, json!(count));
            entry["path"] = json!(path);
            libraries.push(entry);
        }
        libraries
    }
}
