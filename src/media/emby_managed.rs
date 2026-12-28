//! Emby managed libraries: `EmbyManagedSetupService` (binding the M3U Editor companion plugin
//! to an integration, and preparing, committing and aborting the library folders it creates
//! under its managed root) and `EmbyJellyfinService::createLibrary()` (finding or creating the
//! Emby library a mapping publishes into, checked against a fail-closed inventory).

use std::net::IpAddr;

use laravel::http::client::{self, PendingRequest, Response};
use laravel::model::update;
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use crate::models::ManagedSetup;
use crate::proxy::media_server::Integration as Connection;
use crate::support::app_time;
use crate::support::json as php;
use crate::support::network_guard::ip_is_private;
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::xtream::library::{
    is_path_within_any_writable_root, is_path_within_writable_root, is_safe_writable_path, json_column, writable_paths,
};

const CONTRACT_VERSION: i64 = 1;

const ORIGIN_BLOCKED_MESSAGE: &str = "Emby managed setup was blocked by the integration security policy.";
const CONNECTION_FAILED_MESSAGE: &str =
    "Emby managed setup could not connect. Check that Emby is reachable, then retry.";
const ENDPOINT_NOT_FOUND_MESSAGE: &str =
    "The Emby managed setup endpoint was not found. Check the companion installation, then retry.";
const REQUEST_REJECTED_MESSAGE: &str =
    "Emby rejected the managed setup request. Check the administrator credential and permissions, then retry.";
const BINDING_CONFLICT_MESSAGE: &str =
    "Emby reported a managed setup binding conflict. Reconnect the integration, then retry.";
const NOT_READY_MESSAGE: &str = "Emby is not ready for managed setup. Check the companion configuration, then retry.";
const INVALID_RESPONSE_MESSAGE: &str =
    "Emby returned an invalid managed setup response. Check the companion configuration, then retry.";
const UNSUPPORTED_VERSION_MESSAGE: &str =
    "The Emby companion does not support managed setup version 1. Update the companion, then retry.";

/// An integration as the managed setup reaches it: its connection and its managed columns.
pub struct Managed {
    pub connection: Connection,
    pub setup: ManagedSetup,
}

impl Managed {
    pub async fn find(id: i64) -> laravel::Result<Option<Self>> {
        let Some(connection) = Connection::query().find(id).await? else {
            return Ok(None);
        };
        let Some(setup) = ManagedSetup::query().find(id).await? else {
            return Ok(None);
        };
        Ok(Some(Self { connection, setup }))
    }

    fn is_emby(&self) -> bool {
        self.setup.kind == "emby"
    }

    /// `getEmbyPublisherWritablePaths()`.
    pub fn writable_paths(&self) -> Vec<String> {
        let registered = match &self.setup.emby_publisher_writable_paths {
            Some(Value::Array(paths)) => paths.clone(),
            Some(Value::Object(paths)) => paths.values().cloned().collect(),
            _ => Vec::new(),
        };
        writable_paths(self.setup.emby_managed_setup_root.as_deref(), &registered)
    }

    /// `available_libraries`, as listed by the last library refresh.
    pub fn libraries(&self) -> Vec<Value> {
        match self.setup.available_libraries.as_ref().map(|libraries| &libraries.0) {
            Some(Value::Array(libraries)) => libraries.clone(),
            Some(Value::Object(libraries)) => libraries.values().cloned().collect(),
            _ => Vec::new(),
        }
    }

    /// A request to the server: its Emby token, JSON, no redirects followed.
    async fn request(&self, request: PendingRequest) -> PendingRequest {
        self.connection
            .guarded(request)
            .await
            .configure_transport(|transport| transport.redirect(client::reqwest::redirect::Policy::none()))
            .header("X-Emby-Token", self.connection.api_key.clone().unwrap_or_default())
            .header("Accept", "application/json")
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.connection.base_url())
    }

    /// The setup's own requests: a 5 second connect and 15 second total timeout.
    async fn setup_request(&self, request: PendingRequest) -> PendingRequest {
        self.request(request)
            .await
            .timeout(15.seconds())
            .configure_transport(|transport| transport.connect_timeout(std::time::Duration::from_secs(5)))
    }

    /// `originIsAllowed()`: a valid host, and without TLS only a private address or a bare
    /// LAN name.
    fn origin_is_allowed(&self) -> bool {
        let host = self.connection.host.clone().unwrap_or_default();
        let host = host.trim_matches(['[', ']']);
        if !host_is_valid(host) {
            return false;
        }
        if self.connection.ssl {
            return true;
        }
        match host.parse::<IpAddr>() {
            Ok(ip) => ip_is_private(ip),
            Err(_) => {
                !host.contains('.')
                    && !Pattern::compile("/^(?:\\d+|0x[0-9a-f]+)$/i").is_ok_and(|pattern| pattern.is_match(host))
            }
        }
    }

    /// `responseOriginIsValid()`: the answer came from the integration's own origin.
    fn response_origin_is_valid(&self, response: &Response) -> bool {
        origins_match(&self.connection.base_url(), response.url())
    }
}

/// `hostIsValid()`.
fn host_is_valid(host: &str) -> bool {
    if host.is_empty()
        || host
            .bytes()
            .any(|byte| byte <= 0x20 || byte == 0x7F || b"@/?#".contains(&byte))
    {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    if host.contains('_')
        && Pattern::compile("/\\A[a-z0-9][a-z0-9_-]{0,62}\\z/i").is_ok_and(|pattern| pattern.is_match(host))
    {
        return true;
    }
    // `FILTER_VALIDATE_DOMAIN` with `FILTER_FLAG_HOSTNAME`
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// `originsMatch()`: scheme, host and port (the scheme's default when unset).
fn origins_match(expected: &str, effective: &str) -> bool {
    let (Ok(expected), Ok(effective)) = (
        client::reqwest::Url::parse(expected),
        client::reqwest::Url::parse(effective),
    ) else {
        return false;
    };
    expected.scheme().eq_ignore_ascii_case(effective.scheme())
        && expected.host_str().map(str::to_lowercase) == effective.host_str().map(str::to_lowercase)
        && expected.port_or_known_default() == effective.port_or_known_default()
}

/// What `setup()` and the library operations answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub success: bool,
    pub message: String,
    pub operation_id: String,
    pub path: Option<String>,
}

impl Operation {
    fn failure(operation_id: &str, message: &str) -> Self {
        Self {
            success: false,
            message: message.to_owned(),
            operation_id: operation_id.to_owned(),
            path: None,
        }
    }
}

/// `setup()`: binds the companion to this integration and stores its confirmed managed root.
pub async fn setup(managed: &Managed) -> laravel::Result<Operation> {
    if !managed.is_emby() || !managed.origin_is_allowed() {
        return Ok(Operation::failure("", ORIGIN_BLOCKED_MESSAGE));
    }
    let response = managed
        .setup_request(client::put(managed.url("/M3uEditor/Managed/Setup/V1")))
        .await
        .json(json!({"IntegrationId": managed.setup.id}))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(client::Error::Status(response)) => *response,
        Err(_) => return Ok(Operation::failure("", CONNECTION_FAILED_MESSAGE)),
    };
    if !managed.response_origin_is_valid(&response) {
        return Ok(Operation::failure("", ORIGIN_BLOCKED_MESSAGE));
    }
    if response.status().as_u16() == 404 {
        return Ok(Operation::failure("", ENDPOINT_NOT_FOUND_MESSAGE));
    }
    if !response.successful() {
        return Ok(Operation::failure("", REQUEST_REJECTED_MESSAGE));
    }
    let Ok(Value::Object(data)) = serde_json::from_slice::<Value>(response.bytes()) else {
        return Ok(Operation::failure("", INVALID_RESPONSE_MESSAGE));
    };
    match data.get("Ready") {
        Some(Value::Bool(false)) => return Ok(Operation::failure("", NOT_READY_MESSAGE)),
        Some(Value::Bool(true)) => {}
        _ => return Ok(Operation::failure("", INVALID_RESPONSE_MESSAGE)),
    }
    if data.get("CapabilityVersion").and_then(Value::as_i64) != Some(CONTRACT_VERSION) {
        return Ok(Operation::failure("", UNSUPPORTED_VERSION_MESSAGE));
    }
    if data.get("IntegrationId").and_then(Value::as_i64) != Some(managed.setup.id) {
        return Ok(Operation::failure("", BINDING_CONFLICT_MESSAGE));
    }
    let Some(root) = data
        .get("ConfirmedRoot")
        .and_then(Value::as_str)
        .filter(|root| is_safe_writable_path(root))
    else {
        return Ok(Operation::failure("", INVALID_RESPONSE_MESSAGE));
    };
    let now: Timestamp = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    update!(ManagedSetup::query().filter(ManagedSetup::id.eq(managed.setup.id)) {
        emby_managed_setup_binding_id: Some(managed.setup.id),
        emby_managed_setup_root: Some(root.to_owned()),
        emby_managed_setup_capability_version: Some(CONTRACT_VERSION as i16),
        emby_managed_setup_contract_version: Some(CONTRACT_VERSION as i16),
    })
    .await?;
    laravel::db::table("media_server_integrations")
        .filter(laravel::db::col("id").eq(managed.setup.id))
        .update(laravel::db::Values::new().set("emby_publisher_capabilities_updated_at", now))
        .await?;
    Ok(Operation {
        success: true,
        message: "Ready".to_owned(),
        operation_id: String::new(),
        path: None,
    })
}

/// `libraryOperationId()`: a stable UUID (version 5 shaped) for one library of the integration.
pub fn library_operation_id(integration_id: i64, name: &str, collection_type: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(
        format!("m3u-editor\0{integration_id}\0{collection_type}\0{name}").as_bytes(),
    ));
    let mut hex: Vec<u8> = digest.into_bytes().into_iter().take(32).collect();
    hex[12] = b'5';
    let nibble = u8::from_str_radix(std::str::from_utf8(&hex[16..17]).unwrap_or("0"), 16).unwrap_or(0);
    hex[16] = format!("{:x}", (nibble & 0x3) | 0x8).as_bytes()[0];
    let hex = String::from_utf8(hex).unwrap_or_default();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// `prepareLibrary()`.
pub async fn prepare_library(managed: &Managed, name: &str, collection_type: &str) -> laravel::Result<Operation> {
    let operation_id = library_operation_id(managed.setup.id, name, collection_type);
    library_operation(managed, "Prepare", &operation_id, Some((name, collection_type)), None).await
}

/// `commitLibrary()`.
pub async fn commit_library(managed: &Managed, operation_id: &str, prepared_path: &str) -> laravel::Result<Operation> {
    library_operation(managed, "Commit", operation_id, None, Some(prepared_path)).await
}

/// `abortLibrary()`.
pub async fn abort_library(managed: &Managed, operation_id: &str, prepared_path: &str) -> laravel::Result<Operation> {
    library_operation(managed, "Abort", operation_id, None, Some(prepared_path)).await
}

/// `libraryOperationRequest()`.
async fn library_operation(
    managed: &Managed,
    action: &str,
    operation_id: &str,
    library: Option<(&str, &str)>,
    expected_path: Option<&str>,
) -> laravel::Result<Operation> {
    let setup = &managed.setup;
    let Some(root) = setup
        .emby_managed_setup_root
        .as_deref()
        .filter(|root| is_safe_writable_path(root))
    else {
        return Ok(Operation::failure(operation_id, UNSUPPORTED_VERSION_MESSAGE));
    };
    if !managed.is_emby()
        || !managed.origin_is_allowed()
        || setup.emby_managed_setup_binding_id != Some(setup.id)
        || setup.emby_managed_setup_capability_version.map(i64::from) != Some(CONTRACT_VERSION)
        || setup.emby_managed_setup_contract_version.map(i64::from) != Some(CONTRACT_VERSION)
    {
        return Ok(Operation::failure(operation_id, UNSUPPORTED_VERSION_MESSAGE));
    }

    let mut payload = json!({"IntegrationId": setup.id, "OperationId": operation_id});
    if let Some((name, collection_type)) = library {
        payload["Name"] = json!(name);
        payload["CollectionType"] = json!(collection_type);
    }
    let url = managed.url(&format!("/M3uEditor/Managed/Libraries/V1/{action}"));
    let request = if action == "Prepare" {
        client::put(url)
    } else {
        client::post(url)
    };
    let response = match managed.setup_request(request).await.json(payload).send().await {
        Ok(response) => response,
        Err(client::Error::Status(response)) => *response,
        Err(_) => return Ok(Operation::failure(operation_id, CONNECTION_FAILED_MESSAGE)),
    };
    if !managed.response_origin_is_valid(&response) {
        return Ok(Operation::failure(operation_id, ORIGIN_BLOCKED_MESSAGE));
    }
    if response.status().as_u16() == 404 {
        return Ok(Operation::failure(operation_id, ENDPOINT_NOT_FOUND_MESSAGE));
    }
    if !response.successful() {
        return Ok(Operation::failure(operation_id, REQUEST_REJECTED_MESSAGE));
    }

    let data: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
    let prepared_path = data.get("PreparedPath").and_then(Value::as_str);
    let state = data.get("State").and_then(Value::as_str);
    let valid_state = match action {
        "Prepare" => matches!(state, Some("prepared" | "committed")),
        "Commit" => state == Some("committed"),
        _ => state == Some("aborted"),
    };
    let path_is_valid = prepared_path.is_some_and(|path| match expected_path {
        None => is_direct_child_path(path, root, library.map(|(_, kind)| kind)),
        Some(expected) => remote_paths_match(path, expected),
    });
    if !data.is_object()
        || data.get("Success") != Some(&Value::Bool(true))
        || data.get("CapabilityVersion").and_then(Value::as_i64) != Some(CONTRACT_VERSION)
        || data.get("IntegrationId").and_then(Value::as_i64) != Some(setup.id)
        || data.get("OperationId").and_then(Value::as_str) != Some(operation_id)
        || !valid_state
        || !path_is_valid
    {
        return Ok(Operation::failure(operation_id, INVALID_RESPONSE_MESSAGE));
    }
    Ok(Operation {
        success: true,
        message: "Ready".to_owned(),
        operation_id: operation_id.to_owned(),
        path: prepared_path.map(str::to_owned),
    })
}

fn normalized(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// `isDirectChildPath()`: a prepared library folder directly under the managed root.
fn is_direct_child_path(path: &str, root: &str, collection_type: Option<&str>) -> bool {
    let Some(collection_type) = collection_type.filter(|kind| matches!(*kind, "movies" | "tvshows")) else {
        return false;
    };
    if !is_safe_writable_path(path) || !is_path_within_writable_root(path, root) {
        return false;
    }
    let path = normalized(path);
    let Some(separator) = path.rfind('/') else {
        return false;
    };
    separator < path.len() - 1
        && remote_paths_match(&path[..separator], &normalized(root))
        && is_prepared_directory_name(&path[separator + 1..], collection_type)
}

/// `preparedLibraryPath()`: the companion-prepared library folder a mapping's output path is
/// in, or `None` when it isn't in one.
pub fn prepared_library_path(managed: &Managed, path: &str, collection_type: &str) -> Option<String> {
    let root = managed.setup.emby_managed_setup_root.as_deref()?;
    if !is_safe_writable_path(path) || !is_path_within_writable_root(path, root) {
        return None;
    }
    let path = normalized(path);
    let root = normalized(root);
    let relative = path.get(root.len() + 1..).unwrap_or("");
    let directory = relative.split('/').next().unwrap_or("");
    is_prepared_directory_name(directory, collection_type).then(|| format!("{root}/{directory}"))
}

/// `isPreparedDirectoryName()`: `{type}-` and 24 hex digits, in any case.
fn is_prepared_directory_name(directory: &str, collection_type: &str) -> bool {
    let Some(rest) = directory
        .get(..collection_type.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(collection_type))
        .and_then(|_| directory.get(collection_type.len()..))
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    rest.len() == 24 && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `remotePathsMatch()`: a Windows path (drive or UNC) compares without case.
fn remote_paths_match(left: &str, right: &str) -> bool {
    let left = normalized(left);
    let right = normalized(right);
    let windows = Pattern::compile("/^(?:[a-z]:|\\/\\/)/i").is_ok_and(|pattern| pattern.is_match(&left));
    if windows {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

/// What `createLibrary()` answers.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryResult {
    pub success: bool,
    pub created: bool,
    pub message: String,
    pub library: Option<Value>,
    pub drift: bool,
}

fn library_result(success: bool, created: bool, message: &str, library: Option<Value>, drift: bool) -> LibraryResult {
    LibraryResult {
        success,
        created,
        message: message.to_owned(),
        library,
        drift,
    }
}

/// `fetchLibraries(withoutRedirecting: true, failClosed: true)` for an admin key: the
/// server's libraries, or `None` when the inventory can't be read.
async fn inventory(managed: &Managed) -> Option<Vec<Value>> {
    let response = managed
        .request(client::get(managed.url("/Library/VirtualFolders")))
        .await
        .timeout(Connection::request_timeout().seconds())
        .send()
        .await
        .ok()?;
    let data: Value = serde_json::from_slice(response.bytes()).ok()?;
    let folders = match data {
        Value::Array(folders) => folders,
        Value::Null => Vec::new(),
        Value::Object(folders) => folders.into_values().collect(),
        _ => return None,
    };
    Some(
        folders
            .into_iter()
            .map(|folder| {
                let kind = folder
                    .get("CollectionType")
                    .and_then(Value::as_str)
                    .filter(|kind| matches!(*kind, "movies" | "tvshows"))
                    .unwrap_or("mixed");
                let locations: Vec<Value> = match folder.get("Locations") {
                    Some(Value::Array(locations)) => locations.clone(),
                    Some(Value::Object(locations)) => locations.values().cloned().collect(),
                    _ => folder
                        .get("Path")
                        .filter(|path| php::truthy(path))
                        .cloned()
                        .into_iter()
                        .collect(),
                };
                let id = folder
                    .get("ItemId")
                    .filter(|id| !id.is_null())
                    .or_else(|| folder.get("Id").filter(|id| !id.is_null()))
                    .cloned()
                    .unwrap_or(json!(""));
                json!({
                    "id": id,
                    "name": folder.get("Name").filter(|name| !name.is_null()).cloned().unwrap_or(json!("Unknown Library")),
                    "type": kind,
                    "paths": locations,
                })
            })
            .collect(),
    )
}

fn library_paths(library: &Value) -> Vec<String> {
    library
        .get("paths")
        .and_then(Value::as_array)
        .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// `createLibrary()`: the library a mapping publishes into, found by its id, or by its name,
/// type and paths, else created (when `create_if_missing`).
pub async fn create_library(
    managed: &Managed,
    name: &str,
    collection_type: &str,
    paths: &[String],
    library_id: Option<&str>,
    create_if_missing: bool,
) -> LibraryResult {
    if !managed.is_emby() {
        return library_result(
            false,
            false,
            "Managed library creation is supported only for Emby.",
            None,
            false,
        );
    }
    if !matches!(collection_type, "movies" | "tvshows") {
        return library_result(false, false, "Invalid Emby library collection type.", None, false);
    }
    let mut unique: Vec<String> = Vec::new();
    for path in paths {
        let path = path.trim().to_owned();
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    let paths = unique;
    if paths.is_empty() || !paths.iter().all(|path| is_safe_writable_path(path)) {
        if library_id.is_some() {
            return library_result(true, false, "Existing Emby library mapping path is unsafe.", None, true);
        }
        return library_result(false, false, "Invalid Emby library path.", None, false);
    }
    let roots = managed.writable_paths();
    if paths.iter().any(|path| !is_path_within_any_writable_root(path, &roots)) {
        if library_id.is_some() {
            return library_result(
                true,
                false,
                "Existing Emby library mapping path is no longer writable.",
                None,
                true,
            );
        }
        return library_result(
            false,
            false,
            "Emby library path is not companion-writable.",
            None,
            false,
        );
    }

    let matches_request = |library: &Value| {
        library.get("name").and_then(Value::as_str) == Some(name)
            && library.get("type").and_then(Value::as_str) == Some(collection_type)
            && paths.iter().all(|path| {
                library_paths(library)
                    .iter()
                    .any(|library_path| is_path_within_writable_root(path, library_path))
            })
    };
    let confirmed = |libraries: Option<Vec<Value>>, created: bool| match libraries
        .and_then(|libraries| libraries.into_iter().find(|library| matches_request(library)))
    {
        Some(library) => library_result(
            true,
            created,
            "Emby library creation was confirmed from inventory.",
            Some(library),
            false,
        ),
        None => library_result(
            false,
            created,
            "Emby library request has an unknown outcome.",
            None,
            false,
        ),
    };

    let Some(existing) = inventory(managed).await else {
        return library_result(
            false,
            false,
            "Emby library request failed before creation.",
            None,
            false,
        );
    };
    if let Some(library_id) = library_id {
        return match existing
            .iter()
            .find(|library| php::to_string(&library["id"]) == library_id)
        {
            Some(library) => library_result(
                true,
                false,
                "Existing Emby library found by ID.",
                Some(library.clone()),
                !matches_request(library),
            ),
            None => library_result(true, false, "Existing Emby library ID was not found.", None, true),
        };
    }
    if let Some(library) = existing.iter().find(|library| matches_request(library)) {
        return library_result(
            true,
            false,
            "Existing managed Emby library found.",
            Some(library.clone()),
            false,
        );
    }
    if let Some(library) = existing
        .iter()
        .find(|library| library.get("name").and_then(Value::as_str) == Some(name))
    {
        return library_result(
            false,
            false,
            "An Emby library with this name has different settings.",
            Some(library.clone()),
            true,
        );
    }
    if let Some(library) = existing.iter().find(|library| {
        library_paths(library).iter().any(|library_path| {
            paths.iter().any(|path| {
                is_path_within_writable_root(path, library_path) || is_path_within_writable_root(library_path, path)
            })
        })
    }) {
        return library_result(
            false,
            false,
            "An Emby library already uses this managed path.",
            Some(library.clone()),
            true,
        );
    }
    if !create_if_missing {
        return library_result(true, false, "Managed Emby library is pending inventory.", None, false);
    }

    let mut payload = json!({
        "Name": name,
        "CollectionType": collection_type,
        "Paths": paths,
        "RefreshLibrary": false,
    });
    if let Some(options) = new_library_options(managed, collection_type, &paths).await {
        payload["LibraryOptions"] = options;
    }
    let response = managed
        .request(client::post(managed.url("/Library/VirtualFolders")))
        .await
        .timeout(Connection::request_timeout().seconds())
        .json(payload)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(client::Error::Status(response)) => *response,
        Err(error) => {
            tracing::warn!(integration_id = managed.setup.id, %error, "EmbyJellyfinService: Library creation failed");
            return confirmed(inventory(managed).await, true);
        }
    };
    if response.server_error() {
        return confirmed(inventory(managed).await, true);
    }
    if !response.successful() {
        return library_result(false, false, "Emby rejected the library request.", None, false);
    }
    match inventory(managed).await {
        Some(libraries) => library_result(
            true,
            true,
            "Emby library created.",
            libraries.into_iter().find(|library| matches_request(library)),
            false,
        ),
        // PHP's fail-closed listing throws after the create, and its catch reconciles again
        None => confirmed(inventory(managed).await, true),
    }
}

/// `newLibraryOptions()`: the options Emby's own web UI sends for a new library, so its
/// metadata and image fetchers start enabled. `None` when they can't be discovered.
async fn new_library_options(managed: &Managed, collection_type: &str, paths: &[String]) -> Option<Value> {
    let response = managed
        .request(client::get(managed.url("/Libraries/AvailableOptions")))
        .await
        .timeout(Connection::request_timeout().seconds())
        .query([("LibraryContentType", collection_type), ("IsNewLibrary", "true")])
        .send()
        .await
        .ok()?;
    let available: Value = serde_json::from_slice(response.bytes()).ok()?;
    let type_options = available.get("TypeOptions").and_then(Value::as_array)?;
    let enabled = |fetchers: Option<&Value>| -> Vec<Value> {
        fetchers
            .and_then(Value::as_array)
            .map(|fetchers| {
                fetchers
                    .iter()
                    .filter(|fetcher| {
                        fetcher.get("Name").is_some_and(Value::is_string)
                            && fetcher.get("DefaultEnabled") == Some(&Value::Bool(true))
                    })
                    .map(|fetcher| fetcher["Name"].clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    let type_options: Vec<Value> = type_options
        .iter()
        .filter(|option| option.get("Type").is_some_and(Value::is_string))
        .map(|option| {
            json!({
                "Type": option["Type"],
                "MetadataFetchers": enabled(option.get("MetadataFetchers")),
                "MetadataFetcherOrder": [],
                "ImageFetchers": enabled(option.get("ImageFetchers")),
                "ImageFetcherOrder": [],
                "ImageOptions": [],
            })
        })
        .collect();
    if type_options.is_empty() {
        return None;
    }
    let mut options = match available.get("DefaultLibraryOptions") {
        Some(Value::Object(defaults)) => defaults.clone(),
        _ => serde_json::Map::new(),
    };
    options.insert(
        "PathInfos".into(),
        Value::Array(paths.iter().map(|path| json!({"Path": path})).collect()),
    );
    options.insert("TypeOptions".into(), Value::Array(type_options));
    Some(Value::Object(options))
}

/// `EmbyLibraryMapping::DEFAULT_OPTIONS`, as its `json` column holds them.
pub fn default_options() -> laravel::db::Raw {
    json_column(&json!({
        "naming": "media-year",
        "nfo": true,
        "versions": true,
        "cleanup": "replace",
        "refresh": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_ids_are_version_5_shaped() {
        let id = library_operation_id(7, "Movies", "movies");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "5");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn prepared_directories_are_typed_hex() {
        assert!(is_prepared_directory_name("movies-0123456789abcdef01234567", "movies"));
        assert!(is_prepared_directory_name("MOVIES-0123456789ABCDEF01234567", "movies"));
        assert!(!is_prepared_directory_name(
            "tvshows-0123456789abcdef01234567",
            "movies"
        ));
        assert!(!is_prepared_directory_name("movies-0123", "movies"));
    }

    #[test]
    fn hosts() {
        assert!(host_is_valid("emby.local"));
        assert!(host_is_valid("192.168.1.5"));
        assert!(host_is_valid("my_server"));
        assert!(!host_is_valid("bad host"));
        assert!(!host_is_valid("-bad.example"));
    }

    #[test]
    fn windows_paths_match_without_case() {
        assert!(remote_paths_match("C:\\Media\\Movies\\", "c:/media/movies"));
        assert!(!remote_paths_match("/media/Movies", "/media/movies"));
    }
}
