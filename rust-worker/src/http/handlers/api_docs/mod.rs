//! The API documentation at `/docs/api` (Scramble's, set up in `AppServiceProvider::setupApi()`
//! and `config/scramble.php`): the editor's API routes, bearer-token secured, for admins when
//! Settings turns the docs on.
//!
//! The routes are closures, which the generator can't read, so each operation is described
//! here by its method and path ([`Doc`]), one module per section (the controllers' `#[Group]`s),
//! with the response schemas they reference in `schemas`.

use laravel::config::Config;
use laravel_openapi::{ApiPath, ApiRoute, OpenApiConfig, OpenApiServiceProvider, SecurityScheme};
use serde_json::{Value, json};

use crate::models::User;
use crate::support::settings::GeneralSettings;

mod channels;
mod custom_playlists;
mod dispatcharr;
mod dvr;
mod epg;
mod groups;
mod playlists;
mod proxy;
mod schemas;
mod user;
mod xtream;

/// The sections, in the docs' order, with their descriptions.
const SECTIONS: [(&str, &str); 10] = [
    (
        "User",
        "Look up the UUIDs of your playlists and EPGs, which the other endpoints take.",
    ),
    (
        "Channels",
        "List, inspect and edit channels, check stream health and manage failovers.",
    ),
    ("Groups", "Create, edit, reorder and delete channel groups."),
    (
        "Playlists",
        "Sync a playlist, update its source, view its statistics and merge its channels.",
    ),
    (
        "Custom Playlists",
        "Manage the channels and group tags of a Custom Playlist.",
    ),
    ("EPG", "Trigger an EPG sync."),
    (
        "Proxy",
        "m3u-proxy status and active streams. Only available when the proxy integration is enabled.",
    ),
    (
        "DVR",
        "Dispatcharr-style DVR endpoints for scheduling, managing, and playing recordings. Authenticate with an API \
         token sent as `Authorization: Bearer <token>`, `X-API-Key: <token>`, `Authorization: ApiKey <token>`, or \
         `?token=<token>` (media requests). The token needs the `view`, `create`, `update` or `delete` ability the \
         endpoint requires.",
    ),
    (
        "Xtream API",
        "Xtream Codes compatible player API, for IPTV players that speak the Xtream protocol.",
    ),
    (
        "Dispatcharr",
        "Dispatcharr-compatible endpoints for clients built against Dispatcharr, such as the emby-xtream plugin.",
    ),
];

/// An operation's documentation: what Scramble read from the controller method's PHPDoc and
/// attributes.
pub(crate) struct Doc {
    method: &'static str,
    path: &'static str,
    id: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    public: bool,
    parameters: Value,
    body: Option<Value>,
    responses: Value,
}

impl Doc {
    fn new(method: &'static str, path: &'static str, id: &'static str, tag: &'static str) -> Self {
        Self {
            method,
            path,
            id,
            tag,
            summary: "",
            description: "",
            public: false,
            parameters: json!([]),
            body: None,
            responses: json!({}),
        }
    }

    fn summary(mut self, summary: &'static str) -> Self {
        self.summary = summary;
        self
    }

    fn description(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    /// No token needed (`@unauthenticated`).
    fn public(mut self) -> Self {
        self.public = true;
        self
    }

    fn parameters(mut self, parameters: Value) -> Self {
        self.parameters = parameters;
        self
    }

    fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    fn responses(mut self, responses: Value) -> Self {
        self.responses = responses;
        self
    }
}

/// Every operation's documentation.
pub(crate) fn docs() -> Vec<Doc> {
    [
        user::operations(),
        channels::operations(),
        groups::operations(),
        playlists::operations(),
        custom_playlists::operations(),
        epg::operations(),
        proxy::operations(),
        dvr::operations(),
        xtream::operations(),
        dispatcharr::operations(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// A response, or the shared one it names by reference.
fn shared(response: &Value) -> Value {
    response
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/components/responses/"))
        .and_then(schemas::response)
        .unwrap_or_else(|| response.clone())
}

/// The method and path of every described operation, for the test that each route has one.
pub fn described() -> Vec<(&'static str, &'static str)> {
    docs().into_iter().map(|doc| (doc.method, doc.path)).collect()
}

/// Fills the generated document's operations from their [`Doc`]s, and adds the sections and
/// schemas.
fn describe(document: &mut laravel_openapi::Document) {
    let docs = docs();
    for (path, operations) in &mut document.paths {
        for (method, operation) in operations.iter_mut() {
            let Some(doc) = docs.iter().find(|doc| doc.method == method && doc.path == path) else {
                continue;
            };
            operation.operation_id = Some(doc.id.to_owned());
            operation.summary = Some(doc.summary.to_owned());
            operation.description = Some(doc.description.to_owned());
            operation.tags = vec![doc.tag.to_owned()];
            operation.parameters = doc.parameters.as_array().cloned().unwrap_or_default();
            operation.request_body = doc.body.clone();
            operation.responses = doc
                .responses
                .as_object()
                .into_iter()
                .flatten()
                .map(|(status, response)| (status.clone(), shared(response)))
                .collect();
            if doc.public {
                operation.security = Some(Vec::new());
            }
        }
    }
    // The paths in the docs' order, each where its first operation is
    let position = |path: &str| docs.iter().position(|doc| doc.path == path).unwrap_or(usize::MAX);
    document
        .paths
        .sort_by(|left, _, right, _| position(left).cmp(&position(right)));
    document.tags = SECTIONS
        .iter()
        .map(|(name, description)| json!({ "name": name, "description": description }))
        .collect();
    document.schemas = schemas::schemas()
        .into_iter()
        .map(|(name, schema)| (name.to_owned(), schema))
        .collect();
}

/// `config/scramble.php`.
pub fn configure(config: &mut Config) {
    let openapi = config.section_mut::<OpenApiConfig>();
    openapi.api_path = ApiPath::new("");
    openapi.info_description = "<h2>Welcome to the m3u editor API!</h2> You will need to use an API token to access \
        the app endpoints.<br/>You can get your token by logging in to the app and visiting the <strong>API \
        Tokens</strong> page.<br/>Make sure to copy and securely store this token for accessing authenticated \
        routes of the API, it will only be shown once."
        .to_owned();
    openapi.ui_title = Some("m3u editor API".to_owned());
    openapi.elements.logo = "/logo.png".to_owned();
    openapi.elements.try_it_credentials_policy = "omit".to_owned();
}

/// The provider, with `setupApi()`'s route filter, bearer security and `viewApiDocs` gate.
pub fn provider() -> OpenApiServiceProvider {
    OpenApiServiceProvider::new()
        .routes(documented)
        .with_document_transformers(|document| {
            document.secure(SecurityScheme::http("bearer"));
            describe(document);
            // `setupApi()`: the editor's version unless `API_VERSION` names one
            if crate::config::api_version().is_none() {
                document.info.version = crate::support::version::version();
            }
        })
        .view_api_docs(|user: User| async move {
            user.is_admin
                && GeneralSettings::load()
                    .await
                    .is_ok_and(|settings| settings.bool("show_api_docs", false))
        })
}

/// The paths Scramble documented: these prefixes, less the short URLs (`playlist/v/`). Fortify's
/// `/user/*` routes are the UI's, and the editor's 405 answers for a path's other methods aren't
/// operations.
fn documented(route: &ApiRoute) -> bool {
    let uri = route.uri.trim_start_matches('/');
    const PREFIXES: &[&str] = &[
        "playlist/",
        "custom-playlist/",
        "epg/",
        "user/",
        "channel/",
        "recordings",
        "series-rules",
        "proxy/",
        "group/",
        "player_api.php",
    ];
    PREFIXES.iter().any(|prefix| uri.starts_with(prefix))
        && !uri.starts_with("playlist/v/")
        && !route.handler.starts_with("laravel_fortify")
        && !METHOD_NOT_ALLOWED
            .iter()
            .any(|(method, path)| route.methods.iter().any(|m| m == method) && uri == *path)
}

/// The routes `sanctum_api` registers only to give the editor's 405 (see "The editor's 405").
const METHOD_NOT_ALLOWED: &[(&str, &str)] = &[
    ("GET", "channel/check-availability"),
    ("GET", "channel/{id}/stability-test"),
    ("GET", "channel/{id}/failovers"),
    ("GET", "channel/bulk-set-failovers"),
    ("GET", "channel/trigger-failover"),
    ("GET", "custom-playlist/{uuid}/channels/{id}"),
    ("GET", "custom-playlist/{uuid}/groups/{id}"),
    ("GET", "group/{id}/move-channels"),
    ("GET", "channel/toggle"),
    ("POST", "proxy/status"),
    ("POST", "proxy/streams/active"),
    ("GET", "channel/bulk-update"),
];
