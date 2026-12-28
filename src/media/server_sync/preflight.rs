//! What `SyncMediaServer::handle()` checks before the library sync: the server's
//! `testConnection()`, AIOStreams' manifest (the whole of an AIOStreams sync) and
//! `validateSelectedLibraries()`.

use std::path::Path;
use std::time::Duration;

use laravel::http::Method;
use laravel::model::update;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::webdav::PROPFIND_BODY;
use super::{Sync, list, request_exception};
use crate::models::{MediaServerConnection, Playlist};
use crate::notifications::{self, Notification};
use crate::support::{hash, json, php_cache, strings};
use laravel::lang;

/// An AIOStreams integration's manifest settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AioStreamsOptions {
    #[serde(default)]
    pub manifest_url: Option<String>,
    #[serde(default)]
    pub enable_all_catalogs: bool,
    /// `aiostreams_selected_catalog_ids ?? []`.
    #[serde(default)]
    pub selected_catalog_ids: Vec<Value>,
    /// `GeneralSettings::$aiostreams_rate_limit ?? 20`.
    pub rate_limit: i64,
}

/// An AIOStreams manifest, as `testConnection()` reads it.
pub(super) struct AioManifest {
    pub catalogs: Vec<Value>,
    pub logo: Option<String>,
    pub prefixes: Vec<String>,
    /// The selected catalogs it still has, unless every catalog is on.
    pub selected: Option<Vec<Value>>,
    pub message: String,
}

/// Whether the library sync goes on after the checks (an AIOStreams sync ends with them).
pub(super) enum Checked {
    Sync,
    Connected,
}

impl Sync<'_> {
    pub(super) async fn preflight(&mut self) -> laravel::Result<Checked> {
        if self.options.kind == "aiostreams" {
            self.connect_aiostreams().await?;
            return Ok(Checked::Connected);
        }
        if let Err(message) = self.test_connection().await {
            return Err(laravel::Error::msg(format!("Connection failed: {message}")));
        }
        self.validate_selected_libraries().await?;
        self.set_progress("progress", 10).await?;
        Ok(Checked::Sync)
    }

    /// `testConnection()`: the failure's message, as each service words it.
    async fn test_connection(&mut self) -> Result<(), String> {
        let result = match self.options.kind.as_str() {
            "plex" => self.probe("/").await.map(drop),
            "local" => self.test_local_paths(),
            "webdav" => self.test_webdav().await,
            _ => self.probe("/System/Info/Public").await.map(drop),
        };
        if let Err(error) = &result {
            tracing::warn!(integration_id = self.options.integration_id, %error, "MediaServerService: Connection test failed");
        }
        result
    }

    /// The Emby/Jellyfin and Plex `testConnection()`: `client()->get()`, retried once a second
    /// later, where a response that neither succeeds nor fails (a 1xx or 3xx) isn't retried.
    pub(super) async fn probe(&self, path: &str) -> Result<Value, String> {
        let url = format!(
            "{}/{}",
            self.options.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let mut attempt = 1;
        loop {
            let mut request = self
                .guarded(laravel::http::client::get(url.clone()))
                .timeout(self.options.request_timeout.seconds());
            for (name, value) in &self.options.headers {
                request = request.header(name, value);
            }
            request = request.header("Accept", "application/json");
            let failure = match answered(request.send().await) {
                Ok(response) if response.successful() => {
                    return Ok(serde_json::from_slice(response.bytes()).unwrap_or(Value::Null));
                }
                Ok(response) if response.status().as_u16() < 400 => {
                    return Err(format!("Server returned status: {}", response.status().as_u16()));
                }
                Ok(response) => request_exception(response.status().as_u16(), response.bytes()),
                Err(error) => error.to_string(),
            };
            if attempt >= 2 {
                return Err(format!("Connection failed: {failure}"));
            }
            attempt += 1;
            laravel::task::sleep(Duration::from_millis(1000)).await;
        }
    }

    /// `LocalMediaService::testConnection()`: at least one configured folder is readable.
    fn test_local_paths(&self) -> Result<(), String> {
        let paths = self
            .options
            .library
            .as_ref()
            .map(|library| &library.paths[..])
            .unwrap_or_default();
        if paths.is_empty() {
            return Err("No media paths configured. Please add at least one media library path.".into());
        }
        let mut valid = 0;
        let mut errors = Vec::new();
        for config in paths.iter().filter(|config| !strings::falsy(&config.path)) {
            let path = Path::new(&config.path);
            if !path.exists() {
                errors.push(format!("Path not found: {}", config.path));
            } else if !path.is_dir() {
                errors.push(format!("Not a directory: {}", config.path));
            } else if std::fs::read_dir(path).is_err() {
                errors.push(format!("Path not readable: {}", config.path));
            } else {
                valid += 1;
            }
        }
        if valid == 0 {
            return Err(format!("No valid paths found. {}", errors.join(" ")));
        }
        Ok(())
    }

    /// `WebDavMediaService::testConnection()`: the server's root, then at least one library path.
    async fn test_webdav(&self) -> Result<(), String> {
        let (library, connection) = self.webdav();
        let base_url = connection.base_url.clone();
        if let Err(error) = self.webdav_propfind(format!("{base_url}/")).await {
            return Err(format!("Cannot reach WebDAV server at {base_url}: {error}"));
        }
        let configured: Vec<&str> = library
            .paths
            .iter()
            .map(|config| config.path.as_str())
            .filter(|path| !strings::falsy(path))
            .collect();
        if configured.is_empty() {
            return Ok(());
        }
        let mut errors = Vec::new();
        for path in &configured {
            let url = format!("{}/{}", base_url.trim_end_matches('/'), path.trim_start_matches('/'));
            match self.webdav_propfind(url).await {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!("Path '{path}': {error}")),
            }
        }
        Err(format!(
            "Server reachable but no library paths are accessible. {}",
            errors.join("; ")
        ))
    }

    /// `propfindUrl()`.
    pub(super) async fn webdav_propfind(&self, url: String) -> Result<(), String> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid method");
        let request = self
            .webdav_request(propfind, url)
            .header("Depth", "1")
            .body(PROPFIND_BODY, "application/xml");
        let status = match answered(request.send().await) {
            Ok(response) if response.status().as_u16() == 207 || response.successful() => return Ok(()),
            Ok(response) => response.status().as_u16(),
            Err(error) => return Err(error.to_string()),
        };
        Err(match status {
            401 => "HTTP 401 Unauthorized - check username/password".into(),
            403 => "HTTP 403 Forbidden - credentials valid but access denied".into(),
            404 => "HTTP 404 Not Found - path does not exist on the server".into(),
            405 => "HTTP 405 Method Not Allowed - server may not support WebDAV".into(),
            status => format!("HTTP {status}"),
        })
    }

    /// `validateSelectedLibraries()`: a warning (and a stats error) for each selected library
    /// the server no longer lists.
    async fn validate_selected_libraries(&mut self) -> laravel::Result<()> {
        if self.options.selected_library_ids.is_empty() {
            return Ok(());
        }
        let current = self.library_ids().await;
        // `array_diff()`, which compares the ids as strings
        let missing: Vec<String> = self
            .options
            .selected_library_ids
            .iter()
            .map(json::to_string)
            .filter(|id| !current.contains(id))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let names: Vec<String> = self
            .options
            .available_libraries
            .iter()
            .filter(|library| {
                let id = library.get("id").unwrap_or(&Value::Null);
                missing
                    .iter()
                    .any(|missing| json::loose_eq(id, &Value::String(missing.clone())))
            })
            .map(|library| library.get("name").map(json::to_string).unwrap_or_default())
            .collect();
        let listed = if names.is_empty() {
            missing.join(", ")
        } else {
            names.join(", ")
        };

        tracing::warn!(
            integration_id = self.options.integration_id,
            missing_library_ids = ?missing,
            missing_library_names = ?names,
            "SyncMediaServer: Some selected libraries no longer exist"
        );
        if let Some(user_id) = notifications::existing_user(self.options.user_id).await? {
            Notification::warning()
                .title("Missing Libraries Detected")
                .body(format!(
                    "The following libraries no longer exist on {}: {listed}. Please update your library selection.",
                    self.options.name
                ))
                .send_to(user_id)
                .await?;
        }
        self.stats.errors.push(format!("Missing libraries: {listed}"));
        Ok(())
    }

    /// The ids of `fetchLibraries()`, as strings (none when the server can't list them).
    async fn library_ids(&mut self) -> Vec<String> {
        let ids = match self.options.kind.as_str() {
            "local" | "webdav" => {
                let local = self.options.kind == "local";
                self.options
                    .library
                    .iter()
                    .flat_map(|library| &library.paths)
                    .filter(|config| !strings::falsy(&config.path))
                    .filter(|config| !local || Path::new(&config.path).exists())
                    .map(|config| Value::String(hash::md5(&config.path)))
                    .collect()
            }
            "plex" => match self.get("/library/sections", &[]).await {
                Ok(data) => list(data.pointer("/MediaContainer/Directory"))
                    .into_iter()
                    .filter(|library| {
                        library
                            .get("type")
                            .is_some_and(|kind| kind == "movie" || kind == "show")
                    })
                    .map(|library| library.get("key").cloned().unwrap_or_else(|| json!("")))
                    .collect(),
                Err(error) => {
                    tracing::error!(integration_id = self.options.integration_id, %error, "PlexService: Error fetching libraries");
                    Vec::new()
                }
            },
            _ if self.options.uses_user_login => {
                let user_id = self.user_id().await;
                match self.get(&format!("/Users/{user_id}/Views"), &[]).await {
                    Ok(data) => list(data.get("Items"))
                        .into_iter()
                        .filter(|view| {
                            !matches!(
                                view.get("CollectionType").and_then(Value::as_str),
                                Some("playlists" | "boxsets" | "livetv" | "channels")
                            )
                        })
                        .map(|view| view.get("Id").cloned().unwrap_or_else(|| json!("")))
                        .collect(),
                    Err(error) => {
                        tracing::error!(integration_id = self.options.integration_id, %error, "EmbyJellyfinService: Error fetching user libraries");
                        Vec::new()
                    }
                }
            }
            _ => match self.get("/Library/VirtualFolders", &[]).await {
                Ok(data) => list(Some(&data))
                    .into_iter()
                    .map(|library| {
                        library
                            .get("ItemId")
                            .filter(|id| !id.is_null())
                            .or(library.get("Id"))
                            .cloned()
                            .unwrap_or_else(|| json!(""))
                    })
                    .collect(),
                Err(error) => {
                    tracing::error!(integration_id = self.options.integration_id, %error, "EmbyJellyfinService: Error fetching libraries");
                    Vec::new()
                }
            },
        };
        ids.iter().map(json::to_string).collect()
    }

    /// The job's AIOStreams branch: the manifest's catalogs stored, the integration and its
    /// playlist completed, the owner notified.
    async fn connect_aiostreams(&mut self) -> laravel::Result<()> {
        let AioManifest {
            catalogs,
            logo,
            prefixes,
            selected,
            message,
        } = self.aiostreams_manifest().await?;

        let stamp = self.stamp();
        let integration =
            MediaServerConnection::query().filter(MediaServerConnection::id.eq(self.options.integration_id));
        update!(integration {
            status: Some("completed".to_owned()),
            progress: Some(100),
            movie_progress: Some(100),
            series_progress: Some(100),
            last_synced_at: Some(stamp),
            aiostreams_catalogs: Some(Value::Array(catalogs)),
            aiostreams_logo: logo,
            aiostreams_meta_id_prefixes: Some(json!(prefixes)),
            updated_at: Some(stamp),
        })
        .await?;
        if let Some(selected) = selected {
            let integration =
                MediaServerConnection::query().filter(MediaServerConnection::id.eq(self.options.integration_id));
            update!(integration {
                aiostreams_selected_catalog_ids: Some(Value::Array(selected)),
            })
            .await?;
        }
        update!(Playlist::query().filter(Playlist::id.eq(self.options.playlist_id)) {
            status: "completed".to_owned(),
            processing: Some(json!([])),
            synced: Some(stamp),
            updated_at: Some(stamp),
        })
        .await?;

        if let Some(user_id) = notifications::existing_user(self.options.user_id).await? {
            Notification::success()
                .title(lang::get!("AIOStreams Connected"))
                .body(message)
                .send_to(user_id)
                .await?;
        }
        Ok(())
    }

    /// `AIOStreamsService::testConnection()`: the manifest, its catalogs, and the selected
    /// catalogs it still has (unless every catalog is on). `Err` is its `MediaServerException`.
    pub(super) async fn aiostreams_manifest(&self) -> laravel::Result<AioManifest> {
        let settings = self.options.aiostreams.clone().unwrap_or_default();
        let Some(manifest_url) = settings.manifest_url.filter(|url| !strings::falsy(url)) else {
            return Err(laravel::Error::msg("No manifest URL configured."));
        };

        // `waitForRateLimit()`
        let limiter = format!("aiostreams-rate-limit-{}", self.options.integration_id);
        if let Some(seconds) = php_cache::rate_limiter_wait(&limiter, settings.rate_limit).await {
            laravel::task::sleep(Duration::from_secs(seconds)).await;
        }
        php_cache::rate_limiter_hit(&limiter, 60).await;

        // `Http::timeout(15)->retry(2, 1000, throw: false)`: only a connection failure throws
        let mut attempt = 1;
        let response = loop {
            match answered(
                self.guarded(laravel::http::client::get(manifest_url.clone()))
                    .timeout(15.seconds())
                    .send()
                    .await,
            ) {
                Ok(response) if response.status().as_u16() < 400 || attempt >= 2 => break response,
                // The transport message quotes the manifest URL, which embeds the addon's credentials
                Err(_) if attempt >= 2 => {
                    return Err(laravel::Error::msg("Could not connect to the manifest URL."));
                }
                _ => {}
            }
            attempt += 1;
            laravel::task::sleep(Duration::from_millis(1000)).await;
        };
        if !response.successful() {
            return Err(laravel::Error::msg(format!(
                "Failed to fetch manifest: HTTP {}",
                response.status().as_u16()
            )));
        }

        let manifest: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
        let filled = |key: &str| manifest.get(key).is_some_and(json::truthy);
        if !filled("id") || !filled("name") {
            return Err(laravel::Error::msg(
                "Response does not appear to be a valid Stremio addon manifest.",
            ));
        }

        let catalogs = manifest_catalogs(&manifest);
        let prefixes = meta_id_prefixes(&manifest);
        let selected = (!settings.enable_all_catalogs).then(|| {
            let valid: Vec<String> = catalogs.iter().map(catalog_key).collect();
            settings
                .selected_catalog_ids
                .iter()
                .filter(|key| valid.contains(&json::to_string(key)))
                .cloned()
                .collect::<Vec<_>>()
        });
        // `"v{$manifest['version']}"`: a missing version is the framework's ErrorException
        let Some(version) = manifest.get("version") else {
            return Err(laravel::Error::msg("Undefined array key \"version\""));
        };
        let message = format!(
            "Connected to {} v{}. Found {} catalogs.",
            json::to_string(&manifest["name"]),
            json::to_string(version),
            catalogs.len()
        );

        Ok(AioManifest {
            catalogs,
            logo: manifest.get("logo").filter(|logo| !logo.is_null()).map(json::to_string),
            prefixes,
            selected,
            message,
        })
    }
}

/// A response, whatever its status (the client reports a failed one as an error).
fn answered(
    result: Result<laravel::http::client::Response, laravel::http::client::Error>,
) -> Result<laravel::http::client::Response, laravel::http::client::Error> {
    match result {
        Err(laravel::http::client::Error::Status(response)) => Ok(*response),
        other => other,
    }
}

/// The manifest's complete catalogs, each with whether it takes a search.
fn manifest_catalogs(manifest: &Value) -> Vec<Value> {
    list(manifest.get("catalogs"))
        .into_iter()
        .filter(|catalog| {
            let filled = |key: &str| catalog.get(key).is_some_and(json::truthy);
            catalog.is_object() && filled("id") && filled("type") && filled("name")
        })
        .map(|catalog| {
            // `collect($catalog['extra'] ?? [])`: a lone value is a list of one
            let extra = match catalog.get("extra") {
                None | Some(Value::Null) => Vec::new(),
                Some(value @ (Value::Array(_) | Value::Object(_))) => list(Some(value)),
                Some(value) => vec![value.clone()],
            };
            let searchable = extra
                .iter()
                .any(|entry| entry.get("name").is_some_and(|name| name == "search"));
            json!({
                "id": catalog["id"],
                "type": catalog["type"],
                "name": catalog["name"],
                "searchable": searchable,
            })
        })
        .collect()
}

/// `MediaServerIntegration::aiostreamsCatalogKey()`.
fn catalog_key(catalog: &Value) -> String {
    format!(
        "{}_{}",
        json::to_string(&catalog["id"]),
        json::to_string(&catalog["type"])
    )
}

/// `extractMetaIdPrefixes()`: the id prefixes the addon's meta resource answers for, `*` for
/// any, none without a meta resource.
fn meta_id_prefixes(manifest: &Value) -> Vec<String> {
    let Some(resources) = manifest
        .get("resources")
        .filter(|resources| resources.is_array() || resources.is_object())
    else {
        return Vec::new();
    };
    let strings_of = |value: Option<&Value>| -> Vec<String> {
        match value {
            Some(value @ (Value::Array(_) | Value::Object(_))) => list(Some(value))
                .into_iter()
                .filter_map(|prefix| prefix.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    };
    let global = manifest.get("idPrefixes").filter(|prefixes| !prefixes.is_null());
    let mut declares_meta = false;
    let mut prefixes: Vec<String> = Vec::new();
    for resource in list(Some(resources)) {
        if resource == "meta" {
            declares_meta = true;
            prefixes.extend(strings_of(global));
        } else if resource.is_object() && resource.get("name").is_some_and(|name| name == "meta") {
            declares_meta = true;
            let own = resource.get("idPrefixes").filter(|prefixes| !prefixes.is_null());
            prefixes.extend(strings_of(own.or(global)));
        }
    }
    if !declares_meta {
        return Vec::new();
    }
    let mut unique: Vec<String> = Vec::new();
    for prefix in prefixes {
        if !unique.contains(&prefix) {
            unique.push(prefix);
        }
    }
    if unique.is_empty() { vec!["*".into()] } else { unique }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_manifest_like_php() {
        let manifest = json!({
            "id": "aio", "name": "AIO", "version": "1.0",
            "idPrefixes": ["tt", 5, "tmdb:"],
            "resources": ["stream", {"name": "meta", "idPrefixes": ["tt", "kitsu:"]}, "meta"],
            "catalogs": [
                {"id": "top", "type": "movie", "name": "Top", "extra": [{"name": "search"}]},
                {"id": "", "type": "movie", "name": "Blank"},
                "nonsense",
                {"id": "shows", "type": "series", "name": "Shows", "extra": [{"name": "genre"}]}
            ]
        });
        assert_eq!(
            manifest_catalogs(&manifest),
            vec![
                json!({"id": "top", "type": "movie", "name": "Top", "searchable": true}),
                json!({"id": "shows", "type": "series", "name": "Shows", "searchable": false}),
            ]
        );
        assert_eq!(meta_id_prefixes(&manifest), vec!["tt", "kitsu:", "tmdb:"]);
        assert_eq!(meta_id_prefixes(&json!({"resources": [{"name": "meta"}]})), vec!["*"]);
        assert!(meta_id_prefixes(&json!({"resources": ["stream"]})).is_empty());
    }
}
