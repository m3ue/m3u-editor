//! Managed library publishing for the M3U Editor companion plugin for Emby
//! (`m3u_editor_register_publisher`, `m3u_editor_catalog`, `m3u_editor_sync_result`), and
//! `EmbyPublicationCatalogService` behind the catalog: every enabled mapping's movies or
//! series with their stream variants, each catalog hashed into a revision the companion
//! reports back once it has published it.

use std::collections::{BTreeMap, HashMap};

use laravel::db::{self, Condition, Raw, Selection, col};
use laravel::model::update;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::validation::{Rule, failing_fields, php_trim};
use super::{Context, Reply, features, login::internal_auth_password, request_error, request_success};
use crate::http::input::Input;
use crate::models::{EmbyLibraryMapping, PublishingIntegration};
use crate::playlist::output::{Playlist, m3u::url_override};
use crate::support::eloquent::{self, CHANNEL, EPISODE};
use crate::support::pcre::Pattern;
use crate::support::{app_time, json as php, numbers, php_url, strings, url};

const CHANNEL_MORPH: &str = "App\\Models\\Channel";
const SERIES_MORPH: &str = "App\\Models\\Series";

/// What the catalog couldn't build: PHP threw, and Laravel answered 500.
struct Fatal;

type Built<T> = Result<T, Fatal>;

fn unavailable() -> Reply {
    request_error(
        "library_publishing_unavailable",
        "Managed library publishing is not available for these credentials.",
        403,
    )
}

/// `apiVersionValidationError()`: a 400 for another API version, else a 422.
fn version_error(input: &Input) -> Reply {
    if input.get("api_version").map_or(0, php::int) != 1 {
        return request_error(
            "unsupported_api_version",
            "The requested API version is not supported.",
            400,
        );
    }
    request_error("invalid_request", "The request parameters are invalid.", 422)
}

/// The effective playlist, when the login may use managed library publishing.
async fn authorized(context: &Context) -> laravel::Result<Option<Playlist>> {
    let effective = features::effective_playlist(&context.login.playlist).await?;
    if !features::library_publishing(effective.as_ref(), &context.login).await? {
        return Ok(None);
    }
    Ok(effective)
}

const API_VERSION: (&str, &[Rule]) = ("api_version", &[Rule::Required, Rule::Integer, Rule::In(&["1"])]);
const INTEGRATION_ID: (&str, &[Rule]) = ("integration_id", &[Rule::Required, Rule::Integer, Rule::Min(1.0)]);

/// The user's enabled Emby integration with this id.
async fn emby_integration(user_id: i64, id: i64) -> laravel::Result<Option<PublishingIntegration>> {
    PublishingIntegration::query()
        .filter(
            PublishingIntegration::id.eq(id)
                & PublishingIntegration::user_id.eq(user_id)
                & PublishingIntegration::kind.eq("emby")
                & PublishingIntegration::enabled.eq(true),
        )
        .first()
        .await
}

/// `m3u_editor_register_publisher`: the folders the companion may write to.
pub async fn register_publisher(context: &Context) -> laravel::Result<Reply> {
    let Some(playlist) = authorized(context).await? else {
        return Ok(unavailable());
    };
    // Paths are trimmed before they're validated
    let mut data = context.input.all().clone();
    if let Some(Value::Array(paths)) = data.get_mut("writable_paths") {
        for path in paths.iter_mut() {
            if let Value::String(text) = path {
                *text = php_trim(text).to_owned();
            }
        }
    } else if let Some(Value::Object(paths)) = data.get_mut("writable_paths") {
        for path in paths.values_mut() {
            if let Value::String(text) = path {
                *text = php_trim(text).to_owned();
            }
        }
    }
    let input = Input::from_map(data);
    let failing = failing_fields(
        &input,
        &[
            API_VERSION,
            INTEGRATION_ID,
            (
                "writable_paths",
                &[Rule::Required, Rule::Array, Rule::List, Rule::Min(1.0), Rule::Max(50.0)],
            ),
            (
                "writable_paths.*",
                &[
                    Rule::Required,
                    Rule::String,
                    Rule::DistinctStrict,
                    Rule::Check(|value| value.as_str().is_some_and(is_safe_writable_path)),
                ],
            ),
        ],
    );
    if !failing.is_empty() {
        return Ok(version_error(&input));
    }
    let paths = items(input.get("writable_paths"));
    let Some(integration) = emby_integration(playlist.user_id, input.get("integration_id").map_or(0, php::int)).await?
    else {
        return Ok(request_error(
            "integration_not_found",
            "The Emby integration was not found.",
            404,
        ));
    };

    // `updateQuietly()`: written only when something changed
    let now = app_time::to_second(context.wall_clock());
    let stored = integration
        .emby_publisher_writable_paths
        .clone()
        .map(php::decoded_as_array);
    if stored.as_ref() != Some(&Value::Array(paths.clone()))
        || integration.emby_publisher_capabilities_updated_at != Some(now)
    {
        PublishingIntegration::query()
            .filter(PublishingIntegration::id.eq(integration.id))
            .update_values(db::values! {
                emby_publisher_writable_paths: json_column(&Value::Array(paths.clone())),
                emby_publisher_capabilities_updated_at: now,
                updated_at: now,
            })
            .await?;
    }
    Ok(request_success(
        json!({
            "integration_id": integration.id,
            "writable_paths": writable_paths(integration.emby_managed_setup_root.as_deref(), &paths),
        }),
        None,
        200,
    ))
}

/// A plain `json` column keeps its text, so it is written as PHP's `json_encode()` text.
pub fn json_column(value: &Value) -> Raw {
    let encoded = php::json_encode_ascii(value);
    db::raw!("{encoded}::json")
}

/// A decoded array's values.
fn items(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `getEmbyPublisherWritablePaths()`: the managed setup's root, then up to 50 registered
/// paths, each once and only when safe.
pub fn writable_paths(managed_root: Option<&str>, registered: &[Value]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    let mut add = |path: &str| {
        if is_safe_writable_path(path) && !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_owned());
        }
    };
    if let Some(root) = managed_root {
        add(php_trim(root));
    }
    for path in registered.iter().take(50) {
        if let Some(path) = path.as_str() {
            add(php_trim(path));
        }
    }
    paths
}

/// `MediaServerIntegration::isSafeWritablePath()`: an absolute Unix path, drive path or UNC
/// share, without traversal, doubled separators or characters Windows rejects.
pub fn is_safe_writable_path(path: &str) -> bool {
    parse_remote_absolute_path(path).is_some()
}

/// `parseRemoteAbsolutePath()`: a safe path's style (Windows or not) and its segments, a
/// Windows path's lowercased (a drive's letter and colon first).
pub fn parse_remote_absolute_path(path: &str) -> Option<(bool, Vec<String>)> {
    let has_control = path.bytes().any(|byte| byte < 0x20 || byte == 0x7F);
    let has_scheme = Pattern::compile("/^[A-Za-z][A-Za-z0-9+.-]*:\\/\\//").is_ok_and(|scheme| scheme.is_match(path));
    if path.is_empty() || path.len() > 1024 || php_trim(path) != path || has_control || has_scheme {
        return None;
    }
    let separator = |character: char| character == '/' || character == '\\';
    let doubled = |text: &str| {
        text.as_bytes()
            .windows(2)
            .any(|pair| separator(pair[0] as char) && separator(pair[1] as char))
    };
    let traversal = |segments: &[&str]| segments.iter().any(|segment| matches!(*segment, "." | ".."));
    let lowered = |segments: &[&str]| {
        segments
            .iter()
            .map(|segment| segment.to_lowercase())
            .collect::<Vec<_>>()
    };
    if path.starts_with("\\\\") || path.starts_with("//") {
        if path.chars().take(3).filter(|character| separator(*character)).count() == 3 {
            return None;
        }
        let body = &path[2..];
        if body.is_empty() || doubled(body) {
            return None;
        }
        let body = body.trim_end_matches(separator);
        let segments: Vec<&str> = body.split(separator).collect();
        return (segments.len() >= 2 && !traversal(&segments) && !invalid_windows_segment(&segments))
            .then(|| (true, lowered(&segments)));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && separator(bytes[2] as char) {
        let body = &path[3..];
        if doubled(body) {
            return None;
        }
        let body = body.trim_end_matches(separator);
        let segments: Vec<&str> = if body.is_empty() {
            Vec::new()
        } else {
            body.split(separator).collect()
        };
        if traversal(&segments) || invalid_windows_segment(&segments) {
            return None;
        }
        let mut parsed = vec![path[..2].to_lowercase()];
        parsed.extend(lowered(&segments));
        return Some((true, parsed));
    }
    if !path.starts_with('/') || path.contains('\\') || path.contains("//") {
        return None;
    }
    let body = path.trim_matches('/');
    let segments: Vec<&str> = if body.is_empty() {
        Vec::new()
    } else {
        body.split('/').collect()
    };
    (!traversal(&segments)).then(|| (false, segments.iter().map(|segment| (*segment).to_owned()).collect()))
}

/// `MediaServerIntegration::isPathWithinWritableRoot()`: the path is the root or inside it.
pub fn is_path_within_writable_root(path: &str, root: &str) -> bool {
    match (parse_remote_absolute_path(path), parse_remote_absolute_path(root)) {
        (Some((path_windows, path)), Some((root_windows, root))) => {
            path_windows == root_windows && root.len() <= path.len() && path[..root.len()] == root[..]
        }
        _ => false,
    }
}

/// `isPathWithinAnyWritableRoot()`.
pub fn is_path_within_any_writable_root(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| is_path_within_writable_root(path, root))
}

/// `hasInvalidWindowsSegment()`.
fn invalid_windows_segment(segments: &[&str]) -> bool {
    const RESERVED: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1",
        "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    segments.iter().any(|segment| {
        segment.is_empty()
            || segment.contains(['<', '>', ':', '"', '|', '?', '*'])
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || RESERVED.contains(&segment.split('.').next().unwrap_or("").to_ascii_lowercase().as_str())
    })
}

/// `m3u_editor_catalog`: every enabled mapping's catalog for the playlist's owner.
pub async fn catalog(context: &Context) -> laravel::Result<Reply> {
    let Some(playlist) = authorized(context).await? else {
        return Ok(unavailable());
    };
    let failing = failing_fields(&context.input, &[API_VERSION]);
    if !failing.is_empty() {
        return Ok(version_error(&context.input));
    }
    let mut builder = Builder {
        user_id: playlist.user_id,
        timezone: context.timezone.clone(),
        now: app_time::to_second(context.wall_clock()),
        base_url: base_url(&context.settings),
        playlists: HashMap::new(),
        custom_playlists: HashMap::new(),
        users: HashMap::new(),
    };
    Ok(match builder.build_for_user().await? {
        Ok(catalog) => Reply::ok(catalog),
        Err(Fatal) => Reply::server_error(),
    })
}

/// `EmbyPublicationCatalogService::buildMapping($mapping)['revision']`, for the UI's publish
/// and reconcile. `None` where PHP would throw.
pub async fn mapping_revision(
    mapping: &EmbyLibraryMapping,
    settings: &crate::support::settings::GeneralSettings,
) -> laravel::Result<Option<String>> {
    let timezone = app_time::timezone(Some(&settings.timezone_name()));
    let mut builder = Builder {
        user_id: mapping.user_id,
        now: app_time::to_second(app_time::wall_clock(app_time::instant(), &timezone)),
        timezone,
        base_url: base_url(settings),
        playlists: HashMap::new(),
        custom_playlists: HashMap::new(),
        users: HashMap::new(),
    };
    Ok(builder
        .build_mapping(mapping)
        .await?
        .ok()
        .map(|catalog| php::to_string(&catalog["revision"])))
}

/// `Channel::getProxyUrl()` without credentials for a channel's columns (`url`, `url_custom`,
/// `is_vod`, `user_id`, `playlist_id`, `custom_playlist_id`, `container_extension`, `id`), or
/// `None` where PHP throws (no playlist).
pub async fn channel_proxy_url(
    settings: &crate::support::settings::GeneralSettings,
    timezone: &laravel::time::tz::TimeZone,
    now: Timestamp,
    channel: &Map<String, Value>,
) -> laravel::Result<Option<String>> {
    ProxyUrls::new(settings, timezone, now).channel(channel).await
}

/// `Channel::getProxyUrl()` for many channels, sharing their playlist and owner lookups.
pub struct ProxyUrls(Builder);

impl ProxyUrls {
    pub fn new(
        settings: &crate::support::settings::GeneralSettings,
        timezone: &laravel::time::tz::TimeZone,
        now: Timestamp,
    ) -> Self {
        Self(Builder {
            user_id: 0,
            timezone: timezone.clone(),
            now,
            base_url: base_url(settings),
            playlists: HashMap::new(),
            custom_playlists: HashMap::new(),
            users: HashMap::new(),
        })
    }

    /// See [`channel_proxy_url`].
    pub async fn channel(&mut self, channel: &Map<String, Value>) -> laravel::Result<Option<String>> {
        self.0.channel_proxy_url(channel).await
    }
}

/// `PlaylistService::getBaseUrl($path)` for a path.
pub fn get_base_url(settings: &crate::support::settings::GeneralSettings, path: &str) -> String {
    base_url(settings).join(path)
}

/// `PlaylistService::getBaseUrl()`'s base: the URL override, else `APP_URL` with `APP_PORT`
/// added when it isn't HTTPS, isn't port 80 and doesn't name the port already.
fn base_url(settings: &crate::support::settings::GeneralSettings) -> Override {
    if let Some(url) = url_override(settings) {
        return Override::Url(url.trim_end_matches('/').to_owned());
    }
    let editor = crate::config::editor();
    let mut url = editor
        .app_url
        .unwrap_or_else(|| "http://localhost".into())
        .trim_end_matches('/')
        .to_owned();
    let port = editor.app_port.unwrap_or_else(|| "36400".into());
    if !url.contains("https") && !strings::falsy(&port) && port != "80" && !url.contains(&format!(":{port}")) {
        url.push(':');
        url.push_str(&port);
    }
    Override::Url(url)
}

enum Override {
    Url(String),
}

impl Override {
    /// `getBaseUrl($path)`.
    fn join(&self, path: &str) -> String {
        let Self::Url(base) = self;
        format!("{base}/{}", path.trim_start_matches('/'))
    }
}

/// A playlist's columns proxy URLs read.
struct ProxyPlaylist {
    uuid: String,
    xtream: bool,
    output: Option<Value>,
    default_auth_mode: Option<String>,
    internal_auth_secret: Option<String>,
}

impl ProxyPlaylist {
    /// `getInternalAuthPassword()`.
    fn internal_password(&self) -> String {
        internal_auth_password(
            &self.uuid,
            self.default_auth_mode.as_deref(),
            self.internal_auth_secret.as_deref(),
        )
    }
}

/// A channel or episode as a variant source: its casts applied (`toArray()`).
type Row = Map<String, Value>;

fn field<'a>(row: &'a Row, key: &str) -> Option<&'a Value> {
    row.get(key).filter(|value| !value.is_null())
}

fn int(row: &Row, key: &str) -> Option<i64> {
    field(row, key).map(php::int)
}

fn text(row: &Row, key: &str) -> Option<String> {
    field(row, key).map(php::to_string)
}

/// `$array[$key] ?? null` inside a decoded column.
fn nested<'a>(row: &'a Row, column: &str, key: &str) -> Option<&'a Value> {
    field(row, column)
        .and_then(|value| value.get(key))
        .filter(|value| !value.is_null())
}

/// A row read whole as JSON, with the id it was loaded through.
#[derive(db::FromRow)]
struct Encoded {
    row: String,
    through: Option<i64>,
}

/// `alias` read whole as JSON (`row`), the way `eloquent::to_array()` applies the model's
/// casts, and `through` (the id it was loaded through). The builder has no row-to-JSON
/// selection, so that column is raw.
fn encoded(alias: Alias, through: &str) -> [Selection; 2] {
    let row = match alias {
        Alias::Channel => db::raw!("row_to_json(c)::text"),
        Alias::Episode => db::raw!("row_to_json(e)::text"),
        Alias::Item => db::raw!("row_to_json(t)::text"),
    };
    [row.alias("row"), col(through).alias("through")]
}

/// The table aliases the catalog reads whole rows from.
#[derive(Clone, Copy)]
enum Alias {
    /// `channels c` (failover channels).
    Channel,
    /// `episodes e`.
    Episode,
    /// `channels t` or `series t` (a mapping's items).
    Item,
}

/// Rows read with `encoded()`, the model's casts applied.
async fn rows(
    query: db::Builder,
    shape: &eloquent::Shape,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<Vec<(Row, Option<i64>)>> {
    let mut found = Vec::new();
    for Encoded { row, through } in query.get::<Encoded>().await? {
        if let Ok(Value::Object(columns)) = serde_json::from_str::<Value>(&row) {
            found.push((eloquent::to_array(shape, columns, timezone), through));
        }
    }
    Ok(found)
}

/// A bigint as PostgreSQL reads one from text (a source identifier bound to an id column),
/// or `None` where PostgreSQL would fail the query.
fn bigint(text: &str) -> Option<i64> {
    let text = text.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A mapping's source, as a constraint on `channels t` or `series t`.
enum Filter {
    /// A VOD group (`group_id`) or series category (`category_id`).
    Column(i64),
    CustomPlaylist {
        id: i64,
        uuid: String,
    },
    DynamicGroup(i64),
    All,
}

impl Filter {
    /// The constraint on `channels t` (or `series t`).
    fn condition(&self, mapping: &EmbyLibraryMapping, series: bool) -> Option<Condition> {
        let (table, morph) = if series {
            ("series", SERIES_MORPH)
        } else {
            ("channels", CHANNEL_MORPH)
        };
        let table_id = format!("{table}.id");
        let label = mapping.source_label.as_str();
        match self {
            Self::All => None,
            Self::Column(id) => Some(col(if series { "t.category_id" } else { "t.group_id" }).eq(*id)),
            Self::DynamicGroup(id) => {
                let members = db::table(table)
                    .join(
                        "dynamic_group_items",
                        col(table_id.as_str()).eq(col("dynamic_group_items.item_id")),
                    )
                    .select([table_id.as_str()])
                    .filter(
                        col("dynamic_group_items.dynamic_group_id").eq(*id)
                            & col("dynamic_group_items.item_type").eq(morph),
                    );
                Some(col("t.id").is_in(members))
            }
            Self::CustomPlaylist { id, uuid } => {
                // Series groups are tagged `{uuid}-category`, channel groups `{uuid}`
                let tag_type = if series {
                    format!("{uuid}-category")
                } else {
                    uuid.clone()
                };
                let (pivot, key) = if series {
                    ("series_custom_playlist", "series_id")
                } else {
                    ("channel_custom_playlist", "channel_id")
                };
                let members = db::table(table)
                    .join(pivot, col(table_id.as_str()).eq(col(format!("{pivot}.{key}").as_str())))
                    .select([table_id.as_str()])
                    .filter(col(format!("{pivot}.custom_playlist_id").as_str()).eq(*id));
                let tagged = |labelled: bool| {
                    db::exists(
                        db::table("tags")
                            .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
                            .filter(
                                col("t.id").eq(col("taggables.taggable_id"))
                                    & col("taggables.taggable_type").eq(morph)
                                    & col("type").eq(tag_type.as_str()),
                            )
                            .when(labelled, |query| query.filter(col("name->en").eq(label))),
                    )
                };
                let in_group = if series {
                    db::exists(
                        db::table("categories")
                            .filter(col("t.category_id").eq(col("categories.id")) & col("name").eq(label)),
                    )
                } else {
                    col("t.group").eq(label)
                };
                Some(col("t.id").is_in(members) & (tagged(true) | (in_group & !tagged(false))))
            }
        }
    }
}

struct Builder {
    user_id: i64,
    timezone: laravel::time::tz::TimeZone,
    now: Timestamp,
    base_url: Override,
    playlists: HashMap<i64, Option<ProxyPlaylist>>,
    custom_playlists: HashMap<i64, Option<ProxyPlaylist>>,
    users: HashMap<i64, Option<String>>,
}

/// A movie item and its sources by variant key.
type MovieEntry = (Map<String, Value>, BTreeMap<String, Vec<Source>>);

/// A series item and its episode items by canonical id.
type ShowEntry = (Map<String, Value>, BTreeMap<String, Map<String, Value>>);

/// One source of a variant, before `formatVariants()` orders and trims them.
struct Source {
    source_id: i64,
    priority: i64,
    sort: f64,
    playback_url: String,
    playlist_id: Option<i64>,
    technical_metadata: Value,
}

impl Builder {
    /// `buildForUser()`.
    async fn build_for_user(&mut self) -> laravel::Result<Built<Value>> {
        let mut catalogs: Vec<Map<String, Value>> = Vec::new();
        let integration_ids: Vec<i64> = PublishingIntegration::query()
            .filter(PublishingIntegration::kind.eq("emby") & PublishingIntegration::enabled.eq(true))
            .get()
            .await?
            .into_iter()
            .map(|integration| integration.id)
            .collect();
        let mappings = EmbyLibraryMapping::query()
            .filter(
                EmbyLibraryMapping::user_id.eq(self.user_id)
                    & EmbyLibraryMapping::enabled.eq(true)
                    & EmbyLibraryMapping::media_server_integration_id.is_in(integration_ids),
            )
            .order_by(EmbyLibraryMapping::id)
            .get()
            .await?;
        for mapping in mappings {
            // Cleanup-pending intents keep their state so Reconcile retries the abort
            if mapping.status == "cleanup_pending" {
                continue;
            }
            if mapping.is_managed && mapping.target_library_id.is_none() {
                self.mark_pending(&mapping).await?;
                continue;
            }
            let catalog = match self.build_mapping(&mapping).await? {
                Ok(catalog) => catalog,
                Err(fatal) => return Ok(Err(fatal)),
            };
            self.apply_planned_revision(&mapping, &catalog).await?;
            catalogs.push(catalog);
        }
        catalogs
            .sort_by(|left, right| php::to_string(&left["mapping_uuid"]).cmp(&php::to_string(&right["mapping_uuid"])));
        let mut catalog = Map::new();
        catalog.insert("api_version".into(), json!(1));
        catalog.insert("full_snapshot".into(), json!(true));
        catalog.insert(
            "mappings".into(),
            Value::Array(catalogs.into_iter().map(Value::Object).collect()),
        );
        Ok(Ok(Value::Object(with_revision(catalog))))
    }

    /// A managed mapping whose library doesn't exist yet waits as pending (`updateQuietly()`).
    async fn mark_pending(&self, mapping: &EmbyLibraryMapping) -> laravel::Result<()> {
        let unchanged = mapping.last_planned_revision.is_none()
            && mapping.status == "pending"
            && mapping.status_summary.as_deref() == Some("Pending")
            && mapping.error_summary.is_none();
        if !unchanged {
            update!(EmbyLibraryMapping::query().filter(EmbyLibraryMapping::id.eq(mapping.id)) {
                last_planned_revision: None,
                status: "pending",
                status_summary: Some("Pending".to_owned()),
                error_summary: None,
                updated_at: Some(self.now),
            })
            .await?;
        }
        Ok(())
    }

    /// `applyPlannedRevision()`: each status transition as its own guarded update, so a
    /// callback landing mid-build isn't overwritten.
    async fn apply_planned_revision(
        &self,
        mapping: &EmbyLibraryMapping,
        catalog: &Map<String, Value>,
    ) -> laravel::Result<()> {
        let revision = php::to_string(&catalog["revision"]);
        let planned = format!("{} top-level items planned.", items(catalog.get("items")).len());
        let preserved = ["failed", "drifted", "cleanup_pending"];
        let this = || EmbyLibraryMapping::query().filter(EmbyLibraryMapping::id.eq(mapping.id));
        let now = Some(self.now);

        update!(this() {
            last_planned_revision: Some(revision.clone()),
            updated_at: now,
        })
        .await?;
        let applied = || {
            this().filter(
                EmbyLibraryMapping::status.is_not_in(preserved)
                    & EmbyLibraryMapping::last_applied_revision.eq(revision.as_str())
                    & EmbyLibraryMapping::last_success_at.is_not_null(),
            )
        };
        update!(applied().filter(
            EmbyLibraryMapping::status.eq("synced")
                & EmbyLibraryMapping::status_summary.is_not_null()
                & EmbyLibraryMapping::status_summary.ne("")
        ) {
            status: "synced",
            error_summary: None,
            updated_at: now,
        })
        .await?;
        update!(applied().filter(
            EmbyLibraryMapping::status.ne("synced")
                | EmbyLibraryMapping::status_summary.is_null()
                | EmbyLibraryMapping::status_summary.eq("")
        ) {
            status: "synced",
            status_summary: Some("Published revision is up to date.".to_owned()),
            error_summary: None,
            updated_at: now,
        })
        .await?;
        update!(this().filter(
            EmbyLibraryMapping::status.is_not_in(preserved)
                & (EmbyLibraryMapping::last_applied_revision.ne(revision.as_str())
                    | EmbyLibraryMapping::last_applied_revision.is_null()
                    | EmbyLibraryMapping::last_success_at.is_null())
        ) {
            status: "planned",
            status_summary: Some(planned),
            error_summary: None,
            updated_at: now,
        })
        .await?;
        Ok(())
    }

    /// `buildMapping()`.
    async fn build_mapping(&mut self, mapping: &EmbyLibraryMapping) -> laravel::Result<Built<Map<String, Value>>> {
        let built = if mapping.collection_type == "movies" {
            self.build_movies(mapping).await?
        } else {
            self.build_series(mapping).await?
        };
        let Ok(built) = built else {
            return Ok(Err(Fatal));
        };
        let mut catalog = Map::new();
        catalog.insert("mapping_uuid".into(), json!(mapping.uuid.to_string()));
        catalog.insert("integration_id".into(), json!(mapping.media_server_integration_id));
        catalog.insert(
            "target_library".into(),
            json!({
                "id": mapping.target_library_id,
                "name": mapping.target_library_name,
                "collection_type": mapping.collection_type,
                "output_path": mapping.output_path,
                // The companion owns published files even when the library already existed
                "managed": true,
            }),
        );
        catalog.insert("options".into(), php::decoded_as_array(mapping.options.clone()));
        catalog.insert("full_snapshot".into(), json!(true));
        catalog.insert(
            "items".into(),
            Value::Array(disambiguate_folders(built).into_iter().map(Value::Object).collect()),
        );
        Ok(Ok(with_revision(catalog)))
    }

    /// `CustomPlaylist::query()->where('user_id', ...)->find($identifier)`: its id and uuid,
    /// `Err` where PostgreSQL rejects the identifier.
    async fn custom_playlist(&self, identifier: &str) -> laravel::Result<Built<Option<(i64, String)>>> {
        let Some(id) = bigint(identifier) else {
            return Ok(Err(Fatal));
        };
        let uuid = db::table("custom_playlists")
            .filter(col("user_id").eq(self.user_id) & col("custom_playlists.id").eq(id))
            .value::<String>("uuid")
            .await?;
        Ok(Ok(uuid.map(|uuid| (id, uuid))))
    }

    /// The mapping's source as a constraint on its items, `None` for a source with no items,
    /// or `Err` where PHP throws.
    async fn filter(&self, mapping: &EmbyLibraryMapping, series: bool) -> laravel::Result<Built<Option<Filter>>> {
        let identifier = mapping.source_identifier.as_str();
        let filter = match (mapping.source_kind.as_str(), series) {
            ("vod_group", false) | ("series_category", true) => match bigint(identifier) {
                Some(id) => Filter::Column(id),
                None => return Ok(Err(Fatal)),
            },
            ("custom_playlist_group", _) => match self.custom_playlist(identifier).await? {
                Ok(Some((id, uuid))) => Filter::CustomPlaylist { id, uuid },
                Ok(None) => return Ok(Ok(None)),
                Err(fatal) => return Ok(Err(fatal)),
            },
            ("dynamic_group", _) => match self
                .dynamic_group(identifier, if series { "series" } else { "vod" })
                .await?
            {
                Ok(Some(id)) => Filter::DynamicGroup(id),
                Ok(None) => return Ok(Ok(None)),
                Err(fatal) => return Ok(Err(fatal)),
            },
            ("all", _) => Filter::All,
            _ => return Ok(Ok(None)),
        };
        Ok(Ok(Some(filter)))
    }

    /// `DynamicGroup::publishableBy($userId)->where('type', $type)->find($identifier)`.
    async fn dynamic_group(&self, identifier: &str, kind: &str) -> laravel::Result<Built<Option<i64>>> {
        let Some(id) = bigint(identifier) else {
            return Ok(Err(Fatal));
        };
        let owned_playlist = db::table("playlists")
            .filter(col("dynamic_groups.playlist_id").eq(col("playlists.id")) & col("user_id").eq(self.user_id));
        let found = db::table("dynamic_groups")
            .filter(
                col("user_id").eq(self.user_id)
                    & col("enabled").eq(true)
                    & col("last_synced_at").is_not_null()
                    & db::exists(owned_playlist)
                    & col("type").eq(kind)
                    & col("dynamic_groups.id").eq(id),
            )
            .exists()
            .await?;
        Ok(Ok(found.then_some(id)))
    }

    /// `buildMovies()`: the mapping's VOD channels by canonical id, each with its variants.
    async fn build_movies(&mut self, mapping: &EmbyLibraryMapping) -> laravel::Result<Built<Vec<Map<String, Value>>>> {
        let filter = match self.filter(mapping, false).await? {
            Ok(Some(filter)) => filter,
            Ok(None) => return Ok(Ok(Vec::new())),
            Err(fatal) => return Ok(Err(fatal)),
        };

        let mut movies: BTreeMap<String, MovieEntry> = BTreeMap::new();
        let mut last_id = 0;
        loop {
            let query = db::table("channels as t")
                .select(encoded(Alias::Item, "t.id"))
                .filter(
                    col("t.user_id").eq(mapping.user_id)
                        & col("t.enabled").eq(true)
                        & col("t.is_vod").eq(true)
                        & col("t.is_aio_failover_clone").eq(false),
                )
                .filter(filter.condition(mapping, false))
                .filter(col("t.id").gt(last_id))
                .order_by(col("t.id").asc())
                .limit(500);
            let chunk = rows(query, &CHANNEL, &self.timezone).await?;
            let Some((last, _)) = chunk.last() else {
                break;
            };
            last_id = int(last, "id").unwrap_or(last_id);
            let ids: Vec<i64> = chunk.iter().filter_map(|(channel, _)| int(channel, "id")).collect();
            let mut failovers: HashMap<i64, Vec<Row>> = HashMap::new();
            let query = db::table("channels as c")
                .join("channel_failovers as f", col("f.channel_failover_id").eq(col("c.id")))
                .select(encoded(Alias::Channel, "f.channel_id"))
                .filter(col("f.channel_id").is_in(ids))
                .order_by(col("f.sort").asc());
            for (failover, through) in rows(query, &CHANNEL, &self.timezone).await? {
                if let Some(through) = through {
                    failovers.entry(through).or_default().push(failover);
                }
            }

            for (channel, _) in &chunk {
                let canonical_id = movie_canonical_id(channel);
                let primary_key = variant_key(channel, true);
                let Some(url) = self.channel_proxy_url(channel).await? else {
                    return Ok(Err(Fatal));
                };
                let (_, variants) = movies
                    .entry(canonical_id.clone())
                    .or_insert_with(|| (movie_item(channel, mapping, &canonical_id), BTreeMap::new()));
                variants.entry(primary_key).or_default().push(Source {
                    source_id: int(channel, "id").unwrap_or(0),
                    priority: 0,
                    sort: field(channel, "sort").map_or(0.0, php::float),
                    playback_url: url,
                    playlist_id: int(channel, "playlist_id"),
                    technical_metadata: field(channel, "stream_stats").cloned().unwrap_or(json!([])),
                });

                let channel_failovers = int(channel, "id")
                    .and_then(|id| failovers.get(&id))
                    .cloned()
                    .unwrap_or_default();
                for (index, failover) in channel_failovers.iter().enumerate() {
                    if !field(failover, "enabled").is_some_and(php::truthy)
                        || int(failover, "user_id") != Some(mapping.user_id)
                    {
                        continue;
                    }
                    let failover_id = int(failover, "id").unwrap_or(0);
                    let key = variant_key(failover, true);
                    if movies[&canonical_id]
                        .1
                        .get(&key)
                        .is_some_and(|sources| sources.iter().any(|source| source.source_id == failover_id))
                    {
                        continue;
                    }
                    let Some(url) = self.channel_proxy_url(failover).await? else {
                        return Ok(Err(Fatal));
                    };
                    let source = Source {
                        source_id: failover_id,
                        priority: 1,
                        sort: index as f64,
                        playback_url: url,
                        playlist_id: int(failover, "playlist_id"),
                        technical_metadata: field(failover, "stream_stats").cloned().unwrap_or(json!([])),
                    };
                    if let Some((_, variants)) = movies.get_mut(&canonical_id) {
                        variants.entry(key).or_default().push(source);
                    }
                }
            }
        }
        Ok(Ok(movies
            .into_values()
            .map(|(mut item, variants)| {
                item.insert("variants".into(), Value::Array(format_variants(variants)));
                item
            })
            .collect()))
    }

    /// `buildSeries()`: the mapping's series by canonical id, each with its episodes.
    async fn build_series(&mut self, mapping: &EmbyLibraryMapping) -> laravel::Result<Built<Vec<Map<String, Value>>>> {
        let filter = match self.filter(mapping, true).await? {
            Ok(Some(filter)) => filter,
            Ok(None) => return Ok(Ok(Vec::new())),
            Err(fatal) => return Ok(Err(fatal)),
        };

        let mut shows: BTreeMap<String, ShowEntry> = BTreeMap::new();
        let mut last_id = 0;
        loop {
            let query = db::table("series as t")
                .select(encoded(Alias::Item, "t.id"))
                .filter(col("t.user_id").eq(mapping.user_id) & col("t.enabled").eq(true))
                .filter(filter.condition(mapping, true))
                .filter(col("t.id").gt(last_id))
                .order_by(col("t.id").asc())
                .limit(100);
            let chunk = rows(query, &SERIES, &self.timezone).await?;
            let Some((last, _)) = chunk.last() else {
                break;
            };
            last_id = int(last, "id").unwrap_or(last_id);
            let series_ids: Vec<i64> = chunk.iter().filter_map(|(series, _)| int(series, "id")).collect();
            let category_ids: Vec<i64> = chunk
                .iter()
                .filter_map(|(series, _)| int(series, "category_id"))
                .collect();
            let categories = self.category_names(&category_ids).await?;

            let query = db::table("episodes as e")
                .select(encoded(Alias::Episode, "e.series_id"))
                .filter(
                    col("e.series_id").is_in(series_ids)
                        & col("e.enabled").eq(true)
                        & col("e.is_aio_failover_clone").eq(false),
                )
                .order_by(col("e.season").asc())
                .order_by(col("e.episode_num").asc())
                .order_by(col("e.id").asc());
            let episodes = rows(query, &EPISODE, &self.timezone).await?;
            let episode_ids: Vec<i64> = episodes.iter().filter_map(|(episode, _)| int(episode, "id")).collect();
            let mut by_series: HashMap<i64, Vec<&Row>> = HashMap::new();
            for (episode, through) in &episodes {
                if let Some(through) = through {
                    by_series.entry(*through).or_default().push(episode);
                }
            }
            let mut failovers: HashMap<i64, Vec<Row>> = HashMap::new();
            if !episode_ids.is_empty() {
                let query = db::table("episodes as e")
                    .join("episode_failovers as f", col("f.episode_failover_id").eq(col("e.id")))
                    .select(encoded(Alias::Episode, "f.episode_id"))
                    .filter(col("f.episode_id").is_in(episode_ids))
                    .order_by(col("f.sort").asc());
                for (failover, through) in rows(query, &EPISODE, &self.timezone).await? {
                    if let Some(through) = through {
                        failovers.entry(through).or_default().push(failover);
                    }
                }
            }

            for (series, _) in &chunk {
                let canonical_id = series_canonical_id(series);
                let category = int(series, "category_id").and_then(|id| categories.get(&id).cloned());
                shows
                    .entry(canonical_id.clone())
                    .or_insert_with(|| (series_item(series, mapping, &canonical_id), BTreeMap::new()));
                let series_episodes = int(series, "id")
                    .and_then(|id| by_series.get(&id))
                    .cloned()
                    .unwrap_or_default();
                for episode in series_episodes {
                    let episode_failovers = int(episode, "id")
                        .and_then(|id| failovers.get(&id))
                        .cloned()
                        .unwrap_or_default();
                    let item = match self
                        .episode_item(episode, &episode_failovers, series, category.as_deref(), &canonical_id)
                        .await?
                    {
                        Ok(item) => item,
                        Err(fatal) => return Ok(Err(fatal)),
                    };
                    let episode_id = php::to_string(&item["canonical_id"]);
                    let Some((_, show_episodes)) = shows.get_mut(&canonical_id) else {
                        continue;
                    };
                    match show_episodes.get_mut(&episode_id) {
                        None => {
                            show_episodes.insert(episode_id, item);
                        }
                        Some(existing) => {
                            let merged =
                                merge_episode_variants(items(existing.get("variants")), items(item.get("variants")));
                            existing.insert("variants".into(), Value::Array(merged));
                        }
                    }
                }
            }
        }
        Ok(Ok(shows
            .into_values()
            .map(|(mut item, episodes)| {
                let mut episodes: Vec<Map<String, Value>> = episodes.into_values().collect();
                episodes.sort_by(|left, right| {
                    let key = |episode: &Map<String, Value>| {
                        (
                            episode.get("season_number").map_or(0, php::int),
                            episode.get("episode_number").map_or(0, php::int),
                            php::to_string(&episode["canonical_id"]),
                        )
                    };
                    key(left).cmp(&key(right))
                });
                item.insert(
                    "episodes".into(),
                    Value::Array(episodes.into_iter().map(Value::Object).collect()),
                );
                item
            })
            .collect()))
    }

    async fn category_names(&self, ids: &[i64]) -> laravel::Result<HashMap<i64, String>> {
        let mut names = HashMap::new();
        if ids.is_empty() {
            return Ok(names);
        }
        let categories = db::table("categories")
            .select(["id", "name"])
            .filter(col("id").is_in(ids.to_vec()))
            .get::<(i64, Option<String>)>()
            .await?;
        for (id, name) in categories {
            if let Some(name) = name {
                names.insert(id, name);
            }
        }
        Ok(names)
    }

    /// `episodeItem()`.
    async fn episode_item(
        &mut self,
        episode: &Row,
        failovers: &[Row],
        series: &Row,
        category: Option<&str>,
        series_canonical_id: &str,
    ) -> laravel::Result<Built<Map<String, Value>>> {
        let ids = normalize_ids(
            field(episode, "tmdb_id")
                .or_else(|| nested(episode, "info", "tmdb_id"))
                .or_else(|| nested(episode, "info", "tmdb")),
            nested(episode, "info", "tvdb_id").or_else(|| nested(episode, "info", "tvdb")),
            nested(episode, "info", "imdb_id").or_else(|| nested(episode, "info", "imdb")),
        );
        let season = int(episode, "season").unwrap_or(0);
        let number = int(episode, "episode_num").unwrap_or(0);
        let id = int(episode, "id").unwrap_or(0);
        let fallback = if season > 0 && number > 0 {
            format!("episode:{series_canonical_id}:s{season:02}e{number:02}")
        } else {
            format!("episode:source:{}", sha256(&id.to_string()))
        };
        let canonical_id = canonical_id_from_ids("episode", &ids, fallback);
        let title = field(episode, "title").cloned().unwrap_or(Value::Null);
        let original_title = nested(episode, "info", "original_title")
            .map(php::to_string)
            .unwrap_or_else(|| php::to_string(&title));

        let mut variants: BTreeMap<String, Vec<Source>> = BTreeMap::new();
        let Some(url) = self.episode_proxy_url(episode).await? else {
            return Ok(Err(Fatal));
        };
        variants.entry(variant_key(episode, false)).or_default().push(Source {
            source_id: id,
            priority: 0,
            sort: 0.0,
            playback_url: url,
            playlist_id: int(episode, "playlist_id"),
            technical_metadata: field(episode, "stream_stats").cloned().unwrap_or(json!([])),
        });
        for (index, failover) in failovers.iter().enumerate() {
            if !field(failover, "enabled").is_some_and(php::truthy)
                || int(failover, "user_id") != int(episode, "user_id")
            {
                continue;
            }
            let Some(url) = self.episode_proxy_url(failover).await? else {
                return Ok(Err(Fatal));
            };
            variants.entry(variant_key(failover, false)).or_default().push(Source {
                source_id: int(failover, "id").unwrap_or(0),
                priority: 1,
                sort: index as f64,
                playback_url: url,
                playlist_id: int(failover, "playlist_id"),
                technical_metadata: field(failover, "stream_stats").cloned().unwrap_or(json!([])),
            });
        }

        let series_name = text(series, "name").unwrap_or_default();
        let ids = json!(ids);
        let mut item = Map::new();
        item.insert("canonical_id".into(), json!(canonical_id));
        item.insert("series_canonical_id".into(), json!(series_canonical_id));
        item.insert("media_type".into(), json!("episode"));
        item.insert("display_title".into(), title.clone());
        item.insert("display_title_source".into(), json!("episode.title"));
        item.insert("original_title".into(), json!(original_title));
        item.insert(
            "original_title_source".into(),
            json!(if nested(episode, "info", "original_title").is_some() {
                "info.original_title"
            } else {
                "episode.title"
            }),
        );
        item.insert("season_number".into(), json!(season));
        item.insert("episode_number".into(), json!(number));
        item.insert("ids".into(), ids.clone());
        item.insert("groups".into(), json!([category.unwrap_or("")]));
        item.insert("relative_folder".into(), json!(format!("season-{season:02}")));
        item.insert(
            "base_filename".into(),
            json!(safe_component(&format!(
                "{series_name}-s{season:02}e{number:02}-{}",
                php::to_string(&title)
            ))),
        );
        item.insert(
            "nfo".into(),
            json!({
                "title": title,
                "original_title": original_title,
                "plot": nested(episode, "info", "plot"),
                "season_number": season,
                "episode_number": number,
                "ids": ids,
            }),
        );
        item.insert("variants".into(), Value::Array(format_variants(variants)));
        Ok(Ok(item))
    }

    async fn playlist(&mut self, id: i64, custom: bool) -> laravel::Result<Option<&ProxyPlaylist>> {
        let cache = if custom {
            &mut self.custom_playlists
        } else {
            &mut self.playlists
        };
        if cache.get(&id).is_none() {
            let row = if custom {
                // A custom playlist is never an Xtream source
                db::table("custom_playlists")
                    .select(["uuid", "default_auth_mode", "internal_auth_secret"])
                    .filter(col("id").eq(id))
                    .first::<(String, Option<String>, Option<String>)>()
                    .await?
                    .map(|(uuid, mode, secret)| (uuid, None, None, mode, secret))
            } else {
                db::table("playlists")
                    .select([
                        "uuid",
                        "xtream",
                        "xtream_config",
                        "default_auth_mode",
                        "internal_auth_secret",
                    ])
                    .filter(col("id").eq(id))
                    .first::<(String, Option<bool>, Option<Value>, Option<String>, Option<String>)>()
                    .await?
            };
            let found = row.map(|(uuid, xtream, config, mode, internal_auth_secret)| ProxyPlaylist {
                uuid,
                xtream: xtream.unwrap_or(false),
                output: config.and_then(|config| config.get("output").filter(|value| !value.is_null()).cloned()),
                default_auth_mode: mode,
                internal_auth_secret,
            });
            cache.insert(id, found);
        }
        Ok(cache.get(&id).and_then(Option::as_ref))
    }

    /// `$user->name ?? 'admin'`, url-encoded.
    async fn owner_name(&mut self, user_id: Option<i64>) -> laravel::Result<String> {
        let Some(user_id) = user_id else {
            return Ok(url::urlencode("admin"));
        };
        let name = match self.users.get(&user_id) {
            Some(name) => name.clone(),
            None => {
                let name = db::table("users")
                    .filter(col("id").eq(user_id))
                    .value::<String>("name")
                    .await?;
                self.users.insert(user_id, name.clone());
                name
            }
        };
        Ok(url::urlencode(name.as_deref().unwrap_or("admin")))
    }

    /// `Channel::getProxyUrl()` without credentials, or `None` where PHP throws (no playlist).
    async fn channel_proxy_url(&mut self, channel: &Row) -> laravel::Result<Option<String>> {
        let original = text(channel, "url_custom")
            .or_else(|| text(channel, "url"))
            .unwrap_or_default();
        let filename = php_url::path(&original).unwrap_or("");
        let is_vod = field(channel, "is_vod").is_some_and(php::truthy);
        let owner = self.owner_name(int(channel, "user_id")).await?;
        // `$this->playlist ?? $this->customPlaylist`
        let standard = match int(channel, "playlist_id") {
            Some(id) => self.playlist(id, false).await?.is_some(),
            None => false,
        };
        let (id, custom) = if standard {
            (int(channel, "playlist_id"), false)
        } else {
            (int(channel, "custom_playlist_id"), true)
        };
        let Some(playlist) = (match id {
            Some(id) => self.playlist(id, custom).await?,
            None => None,
        }) else {
            return Ok(None);
        };
        let format = if filename.ends_with(".m3u8") {
            "m3u8".to_owned()
        } else if filename.ends_with(".mpd") {
            "mpd".to_owned()
        } else if filename.ends_with(".ts") {
            "ts".to_owned()
        } else if is_vod {
            text(channel, "container_extension").unwrap_or_else(|| "mkv".into())
        } else if playlist.xtream {
            playlist.output.as_ref().map_or_else(|| "ts".into(), php::to_string)
        } else {
            text(channel, "container_extension").unwrap_or_else(|| "ts".into())
        };
        let kind = if is_vod { "movie" } else { "live" };
        let password = url::urlencode(&playlist.internal_password());
        let path = format!(
            "/{kind}/{owner}/{password}/{}.{format}",
            int(channel, "id").unwrap_or(0)
        );
        Ok(Some(format!(
            "{}?proxy=true",
            self.base_url.join(&path).trim_end_matches('.')
        )))
    }

    /// `Episode::getProxyUrl()` without credentials, or `None` where PHP throws.
    async fn episode_proxy_url(&mut self, episode: &Row) -> laravel::Result<Option<String>> {
        let original = text(episode, "url").unwrap_or_default();
        let filename = php_url::path(&original).unwrap_or("");
        let owner = self.owner_name(int(episode, "user_id")).await?;
        let Some(playlist) = (match int(episode, "playlist_id") {
            Some(id) => self.playlist(id, false).await?,
            None => None,
        }) else {
            return Ok(None);
        };
        let format = if filename.ends_with(".m3u8") {
            "m3u8".to_owned()
        } else if filename.ends_with(".ts") {
            "ts".to_owned()
        } else if playlist.xtream {
            playlist.output.as_ref().map_or_else(|| "mkv".into(), php::to_string)
        } else {
            text(episode, "container_extension").unwrap_or_else(|| "mkv".into())
        };
        let password = url::urlencode(&playlist.internal_password());
        let path = format!(
            "/series/{owner}/{password}/{}.{format}",
            int(episode, "id").unwrap_or(0)
        );
        Ok(Some(format!(
            "{}?proxy=true",
            self.base_url.join(&path).trim_end_matches('.')
        )))
    }
}

/// `App\Models\Series`' casts the catalog reads.
const SERIES: eloquent::Shape = eloquent::Shape {
    table: "series",
    casts: &[
        ("id", eloquent::Cast::Integer),
        ("category_id", eloquent::Cast::Integer),
        ("tmdb_id", eloquent::Cast::Integer),
        ("tvdb_id", eloquent::Cast::Integer),
        ("imdb_id", eloquent::Cast::String),
        ("metadata", eloquent::Cast::Array),
    ],
    excludes_clones: false,
    accessor: None,
};

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// `withRevision()`: the catalog with the hash of itself (without the revision) appended.
fn with_revision(mut catalog: Map<String, Value>) -> Map<String, Value> {
    let revision = sha256(&php::json_encode_unescaped(&Value::Object(catalog.clone())));
    catalog.insert("revision".into(), json!(revision));
    catalog
}

/// `safeComponent()`: a slug of the first 150 columns, or `unknown`.
fn safe_component(value: &str) -> String {
    let slug = strings::slug(&strings::str_limit(value, 150));
    if slug.is_empty() { "unknown".into() } else { slug }
}

/// `normalizeIds()`.
fn normalize_ids(tmdb: Option<&Value>, tvdb: Option<&Value>, imdb: Option<&Value>) -> Map<String, Value> {
    let integer = |value: Option<&Value>| value.filter(|value| php::is_numeric(value)).map(php::int);
    let string = |value: Option<&Value>| {
        value
            .filter(|value| !value.is_array() && !value.is_object() && !value.is_null())
            .map(|value| php_trim(&php::to_string(value)).to_owned())
            .filter(|value| !value.is_empty())
    };
    let mut ids = Map::new();
    ids.insert("tmdb".into(), json!(integer(tmdb)));
    ids.insert("tvdb".into(), json!(integer(tvdb)));
    ids.insert("imdb".into(), json!(string(imdb)));
    ids
}

/// `canonicalIdFromIds()`: TMDB, then TVDB, then IMDb, else the fallback.
fn canonical_id_from_ids(media_type: &str, ids: &Map<String, Value>, fallback: String) -> String {
    if let Some(tmdb) = ids.get("tmdb").and_then(Value::as_i64) {
        return format!("{media_type}:tmdb:{tmdb}");
    }
    if let Some(tvdb) = ids.get("tvdb").and_then(Value::as_i64) {
        return format!("{media_type}:tvdb:{tvdb}");
    }
    if let Some(imdb) = ids.get("imdb").and_then(Value::as_str) {
        return format!("{media_type}:imdb:{}", imdb.to_lowercase());
    }
    fallback
}

/// `$channel->tmdb_id ?? $info['tmdb_id'] ?? ...` for movies.
fn movie_ids(channel: &Row) -> Map<String, Value> {
    let pick = |column: &str, info: [&str; 2], movie_data: &str| {
        field(channel, column)
            .or_else(|| nested(channel, "info", info[0]))
            .or_else(|| nested(channel, "info", info[1]))
            .or_else(|| nested(channel, "movie_data", movie_data))
    };
    normalize_ids(
        pick("tmdb_id", ["tmdb_id", "tmdb"], "tmdb_id"),
        pick("tvdb_id", ["tvdb_id", "tvdb"], "tvdb_id"),
        pick("imdb_id", ["imdb_id", "imdb"], "imdb_id"),
    )
}

fn display_title(channel: &Row) -> String {
    let title = ["title_custom", "title", "name_custom", "name"]
        .iter()
        .find_map(|key| field(channel, key))
        .map(php::to_string)
        .unwrap_or_default();
    php_trim(&title).to_owned()
}

/// `movieYear()`.
fn movie_year(channel: &Row) -> Option<i64> {
    let value = field(channel, "year")
        .or_else(|| nested(channel, "info", "year"))
        .or_else(|| nested(channel, "movie_data", "year"))?;
    if php::is_numeric(value) {
        let text = php::to_string(value);
        return Some(numbers::int(&text.chars().take(4).collect::<String>()));
    }
    leading_year(value)
}

/// `preg_match('/^(\d{4})/', $value)` of a string.
fn leading_year(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    let digits: String = text.chars().take(4).collect();
    (digits.len() == 4 && digits.bytes().all(|byte| byte.is_ascii_digit())).then(|| numbers::int(&digits))
}

fn movie_canonical_id(channel: &Row) -> String {
    let year = movie_year(channel).map_or_else(|| "unknown".to_owned(), |year| year.to_string());
    let identity = text(channel, "uuid")
        .filter(|uuid| !strings::falsy(uuid))
        .unwrap_or_else(|| int(channel, "id").unwrap_or(0).to_string());
    let fallback = format!(
        "movie:title:{}:{year}:{}",
        safe_component(&display_title(channel)),
        sha256(&identity)
    );
    canonical_id_from_ids("movie", &movie_ids(channel), fallback)
}

/// `genreList()`: names from a comma-separated string or a list, without blanks, repeats or
/// the `Uncategorized` placeholder.
fn genre_list(value: Option<&Value>) -> Vec<String> {
    let genres: Vec<Value> = match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        other => php::to_string(other.unwrap_or(&Value::Null))
            .split(',')
            .map(|genre| json!(genre))
            .collect(),
    };
    let mut list: Vec<String> = Vec::new();
    for genre in genres {
        let Some(genre) = genre.as_str() else {
            continue;
        };
        let genre = php_trim(genre).to_owned();
        if genre.is_empty() || genre.eq_ignore_ascii_case("Uncategorized") {
            continue;
        }
        if !list
            .iter()
            .any(|existing| php::loose_eq(&json!(existing), &json!(genre)))
        {
            list.push(genre);
        }
    }
    list
}

/// `movieItem()`.
fn movie_item(channel: &Row, mapping: &EmbyLibraryMapping, canonical_id: &str) -> Map<String, Value> {
    let display = display_title(channel);
    let (original, original_source) =
        if let Some(title) = nested(channel, "info", "original_title").filter(|title| php::truthy(title)) {
            (php::to_string(title), "info.original_title")
        } else if let Some(title) = nested(channel, "movie_data", "original_title").filter(|title| php::truthy(title)) {
            (php::to_string(title), "movie_data.original_title")
        } else {
            (display.clone(), "display_title")
        };
    let year = movie_year(channel);
    let ids = json!(movie_ids(channel));
    let component = safe_component(php_trim(&format!(
        "{display} {}",
        year.map(|year| year.to_string()).unwrap_or_default()
    )));
    let plot = nested(channel, "info", "plot")
        .or_else(|| nested(channel, "movie_data", "plot"))
        .or_else(|| nested(channel, "movie_data", "description"));
    let genres = nested(channel, "info", "genre").or_else(|| nested(channel, "movie_data", "genre"));

    let mut item = Map::new();
    item.insert("canonical_id".into(), json!(canonical_id));
    item.insert("media_type".into(), json!("movie"));
    item.insert("display_title".into(), json!(display));
    item.insert(
        "display_title_source".into(),
        json!(if field(channel, "title_custom").is_some() {
            "channel.title_custom"
        } else {
            "channel.title"
        }),
    );
    item.insert("original_title".into(), json!(original));
    item.insert("original_title_source".into(), json!(original_source));
    item.insert("year".into(), json!(year));
    item.insert("ids".into(), ids.clone());
    item.insert("groups".into(), json!([mapping.source_label]));
    item.insert("relative_folder".into(), json!(component));
    item.insert("base_filename".into(), json!(component));
    item.insert(
        "nfo".into(),
        json!({
            "title": display,
            "original_title": original,
            "year": year,
            "plot": plot,
            "genres": genre_list(genres),
            "ids": ids,
        }),
    );
    item.insert("variants".into(), json!([]));
    item
}

/// `seriesYear()`.
fn series_year(series: &Row) -> Option<i64> {
    let value = field(series, "release_date").or_else(|| nested(series, "metadata", "year"))?;
    if let Some(year) = leading_year(value) {
        return Some(year);
    }
    php::is_numeric(value).then(|| php::int(value))
}

fn series_ids(series: &Row) -> Map<String, Value> {
    let pick = |column: &str, keys: [&str; 2]| {
        field(series, column)
            .or_else(|| nested(series, "metadata", keys[0]))
            .or_else(|| nested(series, "metadata", keys[1]))
    };
    normalize_ids(
        pick("tmdb_id", ["tmdb_id", "tmdb"]),
        pick("tvdb_id", ["tvdb_id", "tvdb"]),
        pick("imdb_id", ["imdb_id", "imdb"]),
    )
}

fn series_canonical_id(series: &Row) -> String {
    let year = series_year(series).map_or_else(|| "unknown".to_owned(), |year| year.to_string());
    let fallback = format!(
        "series:title:{}:{year}:{}",
        safe_component(&text(series, "name").unwrap_or_default()),
        sha256(&int(series, "id").unwrap_or(0).to_string())
    );
    canonical_id_from_ids("series", &series_ids(series), fallback)
}

/// `seriesItem()`.
fn series_item(series: &Row, mapping: &EmbyLibraryMapping, canonical_id: &str) -> Map<String, Value> {
    let name = field(series, "name").cloned().unwrap_or(Value::Null);
    let name_text = php::to_string(&name);
    let year = series_year(series);
    let ids = json!(series_ids(series));
    let (original, original_source) = match (
        nested(series, "metadata", "original_name"),
        nested(series, "metadata", "original_title"),
    ) {
        (Some(original), _) => (php::to_string(original), "metadata.original_name"),
        (None, Some(original)) => (php::to_string(original), "metadata.original_title"),
        _ => (name_text.clone(), "series.name"),
    };
    let folder = safe_component(php_trim(&format!(
        "{name_text} {}",
        year.map(|year| year.to_string()).unwrap_or_default()
    )));

    let mut item = Map::new();
    item.insert("canonical_id".into(), json!(canonical_id));
    item.insert("media_type".into(), json!("series"));
    item.insert("display_title".into(), name.clone());
    item.insert("display_title_source".into(), json!("series.name"));
    item.insert("original_title".into(), json!(original));
    item.insert("original_title_source".into(), json!(original_source));
    item.insert("year".into(), json!(year));
    item.insert("ids".into(), ids.clone());
    item.insert("groups".into(), json!([mapping.source_label]));
    item.insert("relative_folder".into(), json!(folder));
    item.insert("base_filename".into(), json!(folder));
    item.insert(
        "nfo".into(),
        json!({
            "title": name,
            "original_title": original,
            "year": year,
            "plot": field(series, "plot"),
            "genres": genre_list(field(series, "genre")),
            "ids": ids,
        }),
    );
    item.insert("episodes".into(), json!([]));
    item
}

/// `variantKey()`: resolution, HDR, codecs, audio language and (for movies) edition, from
/// the first video and audio streams of the probe.
fn variant_key(source: &Row, is_channel: bool) -> String {
    let mut video: Option<&Value> = None;
    let mut audio: Option<&Value> = None;
    let stats = field(source, "stream_stats");
    let entries: Vec<&Value> = match stats {
        Some(Value::Array(entries)) => entries.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    };
    for entry in entries {
        let Some(stream) = entry.get("stream").filter(|stream| !stream.is_null()) else {
            continue;
        };
        let kind = stream.get("codec_type").and_then(Value::as_str);
        if kind == Some("video") && video.is_none() {
            video = Some(stream);
        }
        if kind == Some("audio") && audio.is_none() {
            audio = Some(stream);
        }
    }
    let get = |stream: Option<&Value>, key: &str| {
        stream
            .and_then(|stream| stream.get(key))
            .filter(|value| !value.is_null())
            .cloned()
    };
    let height = get(video, "height").map(|height| php::int(&height));
    let resolution = match height {
        Some(height) if height >= 2160 => "2160p".to_owned(),
        Some(height) if height >= 1440 => "1440p".to_owned(),
        Some(height) if height >= 1080 => "1080p".to_owned(),
        Some(height) if height >= 720 => "720p".to_owned(),
        Some(height) if height > 0 => format!("{height}p"),
        _ => "unknown".to_owned(),
    };
    let transfer =
        get(video, "color_transfer").map_or_else(String::new, |transfer| php::to_string(&transfer).to_lowercase());
    let hdr = match transfer.as_str() {
        "" => "unknown",
        "smpte2084" | "arib-std-b67" => "hdr",
        _ => "sdr",
    };
    let component = |value: Option<Value>| {
        safe_component(&value.map_or_else(|| "unknown".to_owned(), |value| php::to_string(&value)))
    };
    let language = audio
        .and_then(|audio| audio.get("tags"))
        .and_then(|tags| tags.get("language"))
        .filter(|language| !language.is_null())
        .cloned();
    let edition = if is_channel {
        field(source, "edition").cloned()
    } else {
        None
    };
    [
        resolution,
        hdr.to_owned(),
        component(get(video, "codec_name")),
        component(get(audio, "codec_name")),
        component(language),
        component(edition),
    ]
    .join("-")
}

/// `formatVariants()`: each variant's sources in priority order, the first preferred.
fn format_variants(grouped: BTreeMap<String, Vec<Source>>) -> Vec<Value> {
    grouped
        .into_iter()
        .filter_map(|(key, mut sources)| {
            sources.sort_by(|left, right| {
                left.priority
                    .cmp(&right.priority)
                    .then(left.sort.total_cmp(&right.sort))
                    .then(left.source_id.cmp(&right.source_id))
            });
            let mut sources = sources.into_iter();
            let preferred = sources.next()?;
            let public = |source: &Source| {
                json!({ "source_id": source.source_id, "playback_url": source.playback_url, "playlist_id": source.playlist_id })
            };
            Some(json!({
                "key": key,
                "preferred": public(&preferred),
                "failover": sources.map(|source| public(&source)).collect::<Vec<_>>(),
                "technical_metadata": preferred.technical_metadata,
            }))
        })
        .collect()
}

/// `mergeEpisodeVariants()`: another copy's sources added as failovers of the same variant.
fn merge_episode_variants(existing: Vec<Value>, additional: Vec<Value>) -> Vec<Value> {
    let mut variants: BTreeMap<String, Value> = existing
        .into_iter()
        .map(|variant| (php::to_string(&variant["key"]), variant))
        .collect();
    for variant in additional {
        let key = php::to_string(&variant["key"]);
        let Some(current) = variants.get_mut(&key) else {
            variants.insert(key, variant);
            continue;
        };
        let mut source_ids: Vec<Value> = std::iter::once(current["preferred"]["source_id"].clone())
            .chain(
                items(current.get("failover"))
                    .iter()
                    .map(|source| source["source_id"].clone()),
            )
            .collect();
        let incoming = std::iter::once(variant["preferred"].clone()).chain(items(variant.get("failover")));
        for source in incoming {
            if source_ids.contains(&source["source_id"]) {
                continue;
            }
            source_ids.push(source["source_id"].clone());
            if let Some(Value::Array(failover)) = current.get_mut("failover") {
                failover.push(source);
            }
        }
    }
    variants.into_values().collect()
}

/// `disambiguateItemFolders()`: folders shared by distinct items get a hash of the item's
/// canonical id (and a counter, should that collide too).
fn disambiguate_folders(mut items: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    let folder = |item: &Map<String, Value>| php::to_string(&item["relative_folder"]);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for item in &items {
        *counts.entry(folder(item).to_ascii_lowercase()).or_default() += 1;
    }
    let mut used: std::collections::HashSet<String> = counts.keys().cloned().collect();
    for item in &mut items {
        let current = folder(item);
        if counts[&current.to_ascii_lowercase()] < 2 {
            continue;
        }
        let base = format!(
            "{}-{}",
            strings::str_limit(&current, 130),
            &sha256(&php::to_string(&item["canonical_id"]))[..16]
        );
        let mut candidate = base.clone();
        let mut suffix = 1;
        while used.contains(&candidate.to_ascii_lowercase()) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        used.insert(candidate.to_ascii_lowercase());
        item.insert("relative_folder".into(), json!(candidate));
        item.insert("base_filename".into(), json!(candidate));
    }
    items
}

/// `EmbyLibraryMapping::redactSummary()`: URLs and secrets masked, control characters
/// spaced, at most 500 columns.
pub fn redact_summary(summary: Option<&str>) -> Option<String> {
    let summary = summary.filter(|summary| !php_trim(summary).is_empty())?;
    let replace = |pattern: &str, subject: String, replacement: &str| {
        Pattern::compile(pattern)
            .ok()
            .and_then(|pattern| pattern.replace_all(&subject, replacement))
            .unwrap_or_default()
    };
    let summary = replace("#https?://[^\\s]+#i", summary.to_owned(), "[redacted-url]");
    let summary = replace(
        "/\\b(api[_-]?key|token|password|secret)\\b\\s*[:=]\\s*[^\\s,;]+/i",
        summary,
        "$1=[redacted]",
    );
    let summary = replace("/[\\x00-\\x1F\\x7F]+/", summary, " ");
    Some(strings::str_limit(php_trim(&summary), 500))
}

/// `m3u_editor_sync_result`: the companion reporting a revision it published (or failed to).
pub async fn sync_result(context: &Context) -> laravel::Result<Reply> {
    let Some(playlist) = authorized(context).await? else {
        return Ok(unavailable());
    };
    let failing = failing_fields(
        &context.input,
        &[
            API_VERSION,
            INTEGRATION_ID,
            ("mapping_uuid", &[Rule::Required, Rule::Uuid]),
            (
                "revision",
                &[Rule::Required, Rule::String, Rule::Regex("/^[a-f0-9]{64}$/")],
            ),
            (
                "status",
                &[Rule::Required, Rule::String, Rule::In(&["success", "failed"])],
            ),
            ("summary", &[Rule::Nullable, Rule::String, Rule::Max(2000.0)]),
            ("error", &[Rule::Nullable, Rule::String, Rule::Max(2000.0)]),
        ],
    );
    if !failing.is_empty() {
        return Ok(version_error(&context.input));
    }
    let input = &context.input;
    let integration_id = input.get("integration_id").map_or(0, php::int);
    let Ok(uuid) = input.string("mapping_uuid").unwrap_or_default().parse::<Uuid>() else {
        return Ok(Reply::server_error());
    };
    let revision = input.string("revision").unwrap_or_default();
    let succeeded = input.string("status").as_deref() == Some("success");
    let summary = input
        .get("summary")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let error = input.get("error").filter(|value| !value.is_null()).map(php::to_string);
    let now = app_time::to_second(context.wall_clock());
    let user_id = playlist.user_id;

    let outcome = db::transaction(async |_| {
        let mapping = EmbyLibraryMapping::query()
            .filter(
                EmbyLibraryMapping::user_id.eq(user_id)
                    & EmbyLibraryMapping::media_server_integration_id.eq(integration_id)
                    & EmbyLibraryMapping::uuid.eq(uuid)
                    & EmbyLibraryMapping::enabled.eq(true),
            )
            .lock_for_update()
            .first()
            .await?;
        let Some(mapping) = mapping else {
            return Ok(Outcome::Error("mapping_not_found"));
        };
        if mapping.last_planned_revision.as_deref().unwrap_or("") != revision {
            return Ok(Outcome::Error("stale_revision"));
        }
        let this = || EmbyLibraryMapping::query().filter(EmbyLibraryMapping::id.eq(mapping.id));
        if !succeeded {
            let status_summary = redact_summary(summary.as_deref());
            let error_summary = redact_summary(error.as_deref());
            if mapping.status != "failed"
                || mapping.status_summary != status_summary
                || mapping.error_summary != error_summary
            {
                update!(this() {
                    status: "failed",
                    status_summary: status_summary,
                    error_summary: error_summary,
                    updated_at: Some(now),
                })
                .await?;
            }
            return Ok(Outcome::Error("sync_failed"));
        }
        if mapping.last_applied_revision.as_deref() == Some(revision.as_str()) {
            return Ok(Outcome::Applied {
                mapping: Box::new(mapping),
                duplicate: true,
                refresh: false,
            });
        }
        let status_summary = redact_summary(summary.as_deref()).unwrap_or_else(|| "Revision applied.".to_owned());
        update!(this() {
            last_applied_revision: Some(revision.clone()),
            last_success_at: Some(now),
            status: "synced",
            status_summary: Some(status_summary),
            error_summary: None,
            updated_at: Some(now),
        })
        .await?;
        let refresh = mapping
            .options
            .get("refresh")
            .filter(|refresh| !refresh.is_null())
            .is_none_or(php::truthy);
        let mapping = Box::new(EmbyLibraryMapping {
            last_applied_revision: Some(revision.clone()),
            ..mapping
        });
        laravel::Result::Ok(Outcome::Applied {
            mapping,
            duplicate: false,
            refresh,
        })
    })
    .await?;

    match outcome {
        Outcome::Error(code) => Ok(match code {
            "mapping_not_found" => request_error("mapping_not_found", "The mapping was not found.", 404),
            "stale_revision" => request_error("stale_revision", "The reported revision is not current.", 409),
            _ => request_error("sync_failed", "The companion reported a failed sync.", 422),
        }),
        Outcome::Applied {
            mapping,
            duplicate,
            refresh,
        } => {
            // A quiet refresh of the server's library, as the editor's own handler does
            if refresh {
                crate::jobs::RefreshMediaServerLibrary::queue_after(mapping.media_server_integration_id, false, 0)
                    .await?;
            }
            Ok(request_success(
                json!({
                    "applied": true,
                    "duplicate": duplicate,
                    "mapping_uuid": mapping.uuid.to_string(),
                    "revision": mapping.last_applied_revision,
                }),
                None,
                200,
            ))
        }
    }
}

enum Outcome {
    Error(&'static str),
    Applied {
        mapping: Box<EmbyLibraryMapping>,
        duplicate: bool,
        refresh: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_writable_paths_as_the_editor_does() {
        for safe in [
            "/mnt/media",
            "/",
            "C:\\Media\\Movies",
            "D:/",
            "\\\\nas\\share\\tv",
            "//nas/share",
        ] {
            assert!(is_safe_writable_path(safe), "{safe}");
        }
        for unsafe_path in [
            "",
            "relative/path",
            "/mnt//media",
            "/mnt/../etc",
            " /mnt",
            "http://host/path",
            "\\\\\\nas\\share",
            "\\\\nas",
            "C:\\con\\x",
            "C:\\bad|name",
            "/mnt\\media",
            "\\\\nas\\share.\\x",
        ] {
            assert!(!is_safe_writable_path(unsafe_path), "{unsafe_path}");
        }
    }

    #[test]
    fn redacts_summaries() {
        assert_eq!(
            redact_summary(Some("Failed https://x.test/a?k=1 api_key: abc123, then\ttoken=zz")),
            Some("Failed [redacted-url] api_key=[redacted], then token=[redacted]".to_owned())
        );
        assert_eq!(redact_summary(Some("   ")), None);
    }

    #[test]
    fn keys_variants_by_probe() {
        let row: Row = serde_json::from_value(json!({
            "stream_stats": [
                {"stream": {"codec_type": "video", "height": 1080, "color_transfer": "SMPTE2084", "codec_name": "hevc"}},
                {"stream": {"codec_type": "audio", "codec_name": "eac3", "tags": {"language": "eng"}}},
            ],
            "edition": "Director's Cut",
        }))
        .unwrap();
        assert_eq!(variant_key(&row, true), "1080p-hdr-hevc-eac3-eng-directors-cut");
        assert_eq!(variant_key(&row, false), "1080p-hdr-hevc-eac3-eng-unknown");
    }
}
