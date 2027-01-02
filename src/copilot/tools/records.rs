//! The resource tools (`AbstractResourceTool` and its List, Search, View, Create, Edit and
//! Delete tools), which the old panel registered per resource and the model reached through
//! `get_tools` and `run_tool`. Here each is one tool taking the resource by its key, over the
//! resources `RESOURCES` lists. Records are scoped to the user's own (`HasUserFiltering`), and a
//! table no user owns only to admins; writes wait for the user's approval.

use futures_util::future::BoxFuture;
use laravel::db::{self, Values, col};
use serde_json::{Map, Value, json};

use laravel::time::Timestamp;

use super::{record_hooks, write_guard};
use crate::copilot::{Context, Tool, integer, json_argument, schema, string};
use crate::models::User;
use crate::support::app_time;

/// What the record tools may write to a resource. Resources with app-level create/delete hooks
/// (UUIDs, viewers, imports, file cleanup, network sync) go through `record_hooks`; the rest
/// take updates of their fields, or nothing.
#[derive(Clone, Copy, PartialEq)]
enum Writes {
    Nothing,
    Updates,
    Everything,
}

/// A resource the record tools reach: its key, labels, table, searchable columns (the
/// resource's `getGloballySearchableAttributes()`), the condition its list page adds, and what
/// may be written.
pub struct Resource {
    pub key: &'static str,
    pub label: &'static str,
    pub plural: &'static str,
    pub table: &'static str,
    search: &'static [&'static str],
    scope: Option<(&'static str, &'static str)>,
    writes: Writes,
}

const fn resource(
    key: &'static str,
    label: &'static str,
    plural: &'static str,
    table: &'static str,
    search: &'static [&'static str],
    scope: Option<(&'static str, &'static str)>,
) -> Resource {
    Resource {
        key,
        label,
        plural,
        table,
        search,
        scope,
        writes: Writes::Updates,
    }
}

impl Resource {
    const fn writes(mut self, writes: Writes) -> Self {
        self.writes = writes;
        self
    }
}

pub const RESOURCES: &[Resource] = &[
    resource(
        "playlists",
        "Playlist",
        "Playlists (Sources)",
        "playlists",
        &["name", "url"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "merged_playlists",
        "Merged Playlist",
        "Merged Playlists",
        "merged_playlists",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "custom_playlists",
        "Custom Playlist",
        "Custom Playlists",
        "custom_playlists",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "playlist_aliases",
        "Playlist Alias",
        "Playlist Aliases",
        "playlist_aliases",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "playlist_auths",
        "Playlist Auth",
        "Playlist Auths",
        "playlist_auths",
        &["name", "username"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "playlist_viewers",
        "Playlist Viewer",
        "Playlist Viewers",
        "playlist_viewers",
        &["name"],
        None,
    )
    .writes(Writes::Nothing),
    resource("epgs", "EPG", "EPGs", "epgs", &["name", "url"], None).writes(Writes::Everything),
    resource("epg_maps", "EPG Map", "EPG Maps", "epg_maps", &["name"], None),
    resource(
        "epg_channels",
        "EPG Channel",
        "EPG Channels",
        "epg_channels",
        &["name", "display_name"],
        None,
    ),
    resource(
        "channels",
        "Live Channel",
        "Live Channels",
        "channels",
        &[
            "title",
            "title_custom",
            "name",
            "name_custom",
            "stream_id",
            "stream_id_custom",
        ],
        Some(("is_vod", "false")),
    ),
    resource(
        "vods",
        "VOD",
        "VOD",
        "channels",
        &[
            "title",
            "title_custom",
            "name",
            "name_custom",
            "stream_id",
            "stream_id_custom",
        ],
        Some(("is_vod", "true")),
    ),
    resource(
        "groups",
        "Group",
        "Groups",
        "groups",
        &["name", "name_internal"],
        Some(("type", "live")),
    ),
    resource(
        "vod_groups",
        "VOD Group",
        "VOD Groups",
        "groups",
        &["name", "name_internal"],
        Some(("type", "vod")),
    ),
    resource(
        "series",
        "Series",
        "Series",
        "series",
        &["name", "plot", "genre", "director"],
        None,
    ),
    resource(
        "categories",
        "Category",
        "Categories",
        "categories",
        &["name", "name_internal"],
        None,
    ),
    resource("networks", "Network", "Networks", "networks", &["name"], None).writes(Writes::Everything),
    resource(
        "media_servers",
        "Media Server",
        "Media Servers",
        "media_server_integrations",
        &["name"],
        None,
    ),
    resource(
        "stream_profiles",
        "Stream Profile",
        "Stream Profiles",
        "stream_profiles",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "stream_file_settings",
        "Stream File Setting",
        "Stream File Settings",
        "stream_file_settings",
        &["name"],
        None,
    ),
    resource(
        "post_processes",
        "Post Process",
        "Post Processing",
        "post_processes",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "channel_scrubbers",
        "Channel Scrubber",
        "Channel Scrubbers",
        "channel_scrubbers",
        &["name"],
        None,
    ),
    resource(
        "aed_profiles",
        "AED Profile",
        "AED Profiles",
        "aed_profiles",
        &["name"],
        None,
    )
    .writes(Writes::Everything),
    resource(
        "tv_devices",
        "TV Device",
        "Registered Devices",
        "tv_devices",
        &["device_name"],
        None,
    )
    .writes(Writes::Nothing),
    resource("plugins", "Plugin", "Plugins", "extension_plugins", &["name"], None).writes(Writes::Nothing),
    resource("users", "User", "Users", "users", &["name", "email"], None).writes(Writes::Nothing),
];

/// Columns the tools never show (`formatRecord()`'s sensitive ones) or write
/// (`stripProtectedFields()`).
const SENSITIVE: &[&str] = &[
    "password",
    "remember_token",
    "two_factor_secret",
    "two_factor_recovery_codes",
    "app_authentication_secret",
];
/// Whether the record tools never write `column` of `table`. A Playlist Auth needs its streaming
/// password to be created, so an admin may set that one, which the tools still never show.
fn is_protected(table: &str, column: &str) -> bool {
    if table == "playlist_auths" && column == "password" {
        return false;
    }
    PROTECTED.contains(&column)
}

const PROTECTED: &[&str] = &[
    "id",
    "created_at",
    "updated_at",
    "deleted_at",
    "password",
    "remember_token",
    "two_factor_secret",
    "two_factor_recovery_codes",
    "two_factor_confirmed_at",
    "app_authentication_secret",
    "user_id",
];

pub(super) fn tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(Records(Kind::Describe)),
        Box::new(Records(Kind::List)),
        Box::new(Records(Kind::Search)),
        Box::new(Records(Kind::View)),
        Box::new(Records(Kind::Create)),
        Box::new(Records(Kind::Update)),
        Box::new(Records(Kind::Delete)),
    ]
}

fn permissions_label(writes: Writes) -> &'static str {
    match writes {
        Writes::Everything => "create/update/delete",
        Writes::Updates => "update only",
        Writes::Nothing => "read-only",
    }
}

/// The resources, as the system prompt lists them.
pub fn listing() -> String {
    RESOURCES
        .iter()
        .map(|resource| {
            format!(
                "- {}: {} ({})",
                resource.key,
                resource.plural,
                permissions_label(resource.writes)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The columns of `table`, in table order.
pub async fn columns(table: &str) -> laravel::Result<Vec<String>> {
    let rows: Vec<(String,)> = db::table("information_schema.columns")
        .select(["column_name"])
        .filter(col("table_schema").eq("public") & col("table_name").eq(table))
        .order_by(col("ordinal_position").asc())
        .get()
        .await?;
    Ok(rows.into_iter().map(|(name,)| name).collect())
}

/// A JSON value bound as text, which PostgreSQL casts to the column's type (an object or a list
/// as its JSON).
pub fn bound(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        other => Some(other.to_string()),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Describe,
    List,
    Search,
    View,
    Create,
    Update,
    Delete,
}

impl Kind {
    fn allows(self, resource: &Resource) -> bool {
        match self {
            Self::Create | Self::Delete => resource.writes == Writes::Everything,
            Self::Update => resource.writes != Writes::Nothing,
            _ => true,
        }
    }

    fn allowed_keys(self) -> Vec<&'static str> {
        RESOURCES
            .iter()
            .filter(|resource| self.allows(resource))
            .map(|resource| resource.key)
            .collect()
    }
}

struct Records(Kind);

impl Tool for Records {
    fn name(&self) -> &'static str {
        match self.0 {
            Kind::Describe => "describe_resource",
            Kind::List => "list_records",
            Kind::Search => "search_records",
            Kind::View => "view_record",
            Kind::Create => "create_record",
            Kind::Update => "update_record",
            Kind::Delete => "delete_record",
        }
    }

    fn label(&self) -> &'static str {
        match self.0 {
            Kind::Describe => "Read a resource's fields",
            Kind::List => "List records",
            Kind::Search => "Search records",
            Kind::View => "View a record",
            Kind::Create => "Create a record",
            Kind::Update => "Update a record",
            Kind::Delete => "Delete a record",
        }
    }

    fn description(&self, _: &Context) -> String {
        match self.0 {
            Kind::Describe => "List a resource's fields, and which of them create_record and update_record may set. Call it before creating or updating a record.",
            Kind::List => "List a resource's records with pagination.",
            Kind::Search => "Search a resource's records by a keyword.",
            Kind::View => "View a single record of a resource by its ID.",
            Kind::Create => "Create a record of a resource. Call describe_resource first for the fields it may set. The user approves it before it runs.",
            Kind::Update => "Update fields of an existing record of a resource. Call describe_resource first for the fields it may set. The user approves it before it runs.",
            Kind::Delete => "Delete a record of a resource by its ID. The user approves it before it runs.",
        }
        .to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        let keys = self.0.allowed_keys();
        let mut properties = json!({"resource": {"type": "string", "enum": keys, "description": "The resource's key"}});
        let mut required = vec!["resource"];
        match self.0 {
            Kind::Describe => {}
            Kind::List => {
                properties["page"] = json!({"type": "integer", "description": "Page number (default: 1)"});
                properties["per_page"] =
                    json!({"type": "integer", "description": "Items per page (default: 15, max: 50)"});
            }
            Kind::Search => {
                properties["query"] = json!({"type": "string", "description": "The search term to look for"});
                properties["limit"] =
                    json!({"type": "integer", "description": "Maximum results to return (default: 10, max: 50)"});
                required.push("query");
            }
            Kind::View | Kind::Delete => {
                properties["id"] = json!({"type": "integer", "description": "The record's ID"});
                required.push("id");
            }
            Kind::Create => {
                properties["data"] = json!({"type": "object", "description": "The fields to set, by name"});
                required.push("data");
            }
            Kind::Update => {
                properties["id"] = json!({"type": "integer", "description": "The record's ID"});
                properties["data"] = json!({"type": "object", "description": "The fields to change, by name"});
                required.extend(["id", "data"]);
            }
        }
        schema(properties, &required)
    }

    fn approval(&self, arguments: &Value) -> Option<String> {
        let resource = find(arguments).map_or("record", |resource| resource.label);
        let id = integer(arguments, "id").unwrap_or_default();
        match self.0 {
            Kind::Create => Some(format!("Create a {resource}.")),
            Kind::Update => Some(format!("Update {resource} #{id}.")),
            Kind::Delete => Some(format!("Delete {resource} #{id}.")),
            _ => None,
        }
    }

    fn run<'a>(&'a self, context: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let Some(resource) = find(&arguments) else {
                let keys: Vec<&str> = RESOURCES.iter().map(|resource| resource.key).collect();
                return Ok(format!("Unknown resource. Use one of: {}.", keys.join(", ")));
            };
            let columns = columns(resource.table).await?;
            let owned = columns.iter().any(|column| column == "user_id");
            if !owned && !context.user.is_admin {
                return Ok(format!("Only admins can reach {}.", resource.plural));
            }
            if !write_guard::may_open(resource.table, &context.user) {
                return Ok(format!(
                    "The user doesn't have the permission to use {}.",
                    resource.plural
                ));
            }
            if !self.0.allows(resource) {
                return Ok(format!(
                    "{} can't be changed this way here. Point the user to its page in M3U Editor instead.",
                    resource.plural
                ));
            }
            let now = app_time::to_second(app_time::now(&context.settings.timezone()));
            let scoped = Scoped {
                resource,
                owned,
                user_id: context.user.id,
                now,
            };
            match self.0 {
                Kind::Describe => describe(resource, &context.user, &columns).await,
                Kind::List => list(&scoped, &arguments).await,
                Kind::Search => search(&scoped, &arguments).await,
                Kind::View => view(&scoped, &arguments).await,
                Kind::Create => create(&scoped, &context.user, &columns, &arguments).await,
                Kind::Update => update(&scoped, &context.user, &columns, &arguments).await,
                Kind::Delete => delete(&scoped, &context.user, &arguments).await,
            }
        })
    }
}

fn find(arguments: &Value) -> Option<&'static Resource> {
    let key = string(arguments, "resource")?;
    RESOURCES.iter().find(|resource| resource.key == key)
}

/// A resource's query, as its list page scopes it: the user's own rows, and the page's condition.
struct Scoped {
    resource: &'static Resource,
    owned: bool,
    user_id: i64,
    /// Now, as the editor writes it.
    now: Timestamp,
}

impl Scoped {
    fn query(&self) -> db::Builder {
        // `row_to_json()` reads every column of any table, which the query builder can't
        // select generically
        db::table(format!("{} as t", self.resource.table).as_str())
            .when(self.owned, |query| query.filter(col("t.user_id").eq(self.user_id)))
            .when_some(self.resource.scope, |query, (column, value)| {
                query.filter(col(format!("t.{column}").as_str()).eq(value))
            })
    }

    async fn rows(&self, query: db::Builder) -> laravel::Result<Vec<Map<String, Value>>> {
        let rows: Vec<(String,)> = query
            .select([db::raw!("row_to_json(t)::text").alias("row")])
            .get()
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(text,)| match serde_json::from_str(&text) {
                Ok(Value::Object(row)) => Some(row),
                _ => None,
            })
            .collect())
    }

    async fn find(&self, id: i64) -> laravel::Result<Option<Map<String, Value>>> {
        Ok(self
            .rows(self.query().filter(col("t.id").eq(id)).limit(1))
            .await?
            .into_iter()
            .next())
    }
}

async fn describe(resource: &Resource, user: &User, columns: &[String]) -> laravel::Result<String> {
    let mut writable = match (resource.writes, user.is_admin) {
        (Writes::Nothing, _) => Vec::new(),
        (_, true) => columns.to_vec(),
        (_, false) => write_guard::writable(resource.table).await?,
    };
    writable.retain(|column| !is_protected(resource.table, column));
    Ok(format!(
        "{} ({} table)\nPermissions: {}\nFields: {}\nWritable fields: {}",
        resource.plural,
        resource.table,
        permissions_label(resource.writes),
        columns.join(", "),
        writable.join(", ")
    ))
}

/// `formatRecord()`: the row's filled columns, long values cut short.
fn summary(row: &Map<String, Value>) -> String {
    row.iter()
        .filter(|(key, value)| !value.is_null() && !SENSITIVE.contains(&key.as_str()))
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text.chars().take(80).collect(),
                other => {
                    let text = other.to_string();
                    if other.is_array() || other.is_object() {
                        text
                    } else {
                        text.chars().take(80).collect()
                    }
                }
            };
            format!("{key}: {text}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

async fn list(scoped: &Scoped, arguments: &Value) -> laravel::Result<String> {
    let page = integer(arguments, "page").unwrap_or(1).max(1);
    let per_page = integer(arguments, "per_page").unwrap_or(15).clamp(1, 50);
    let total = scoped.query().count().await? as i64;
    let rows = scoped
        .rows(
            scoped
                .query()
                .order_by(col("t.id").asc())
                .offset(((page - 1) * per_page) as u64)
                .limit(per_page as u64),
        )
        .await?;
    if rows.is_empty() {
        return Ok(format!("No {} found.", scoped.resource.plural));
    }
    let last_page = ((total + per_page - 1) / per_page).max(1);
    let mut lines = vec![
        format!(
            "{} - Page {page} of {last_page} ({total} total)",
            scoped.resource.plural
        ),
        String::new(),
    ];
    lines.extend(rows.iter().map(|row| format!("- #{}: {}", row["id"], summary(row))));
    Ok(lines.join("\n"))
}

async fn search(scoped: &Scoped, arguments: &Value) -> laravel::Result<String> {
    let query = string(arguments, "query").unwrap_or_default();
    let limit = integer(arguments, "limit").unwrap_or(10).clamp(1, 50);
    let matches = scoped
        .resource
        .search
        .iter()
        .map(|column| col(format!("t.{column}").as_str()).contains(query.as_str()));
    let rows = scoped
        .rows(scoped.query().filter(db::any(matches)).limit(limit as u64))
        .await?;
    if rows.is_empty() {
        return Ok(format!("No {} found matching '{query}'.", scoped.resource.plural));
    }
    let mut lines = vec![
        format!(
            "Search results for '{query}' in {} ({} found):",
            scoped.resource.plural,
            rows.len()
        ),
        String::new(),
    ];
    lines.extend(rows.iter().map(|row| format!("- #{}: {}", row["id"], summary(row))));
    Ok(lines.join("\n"))
}

async fn view(scoped: &Scoped, arguments: &Value) -> laravel::Result<String> {
    let id = integer(arguments, "id").unwrap_or_default();
    let Some(row) = scoped.find(id).await? else {
        return Ok(format!("{} #{id} not found.", scoped.resource.label));
    };
    let mut lines = vec![format!("{} #{id}:", scoped.resource.label), String::new()];
    lines.extend(
        row.iter()
            .filter(|(key, _)| !SENSITIVE.contains(&key.as_str()))
            .map(|(key, value)| match value {
                Value::String(text) => format!("  {key}: {text}"),
                other => format!("  {key}: {other}"),
            }),
    );
    Ok(lines.join("\n"))
}

/// The fields a write may set: known columns, without the protected ones.
fn writable(table: &str, columns: &[String], arguments: &Value) -> Result<Vec<(String, Option<String>)>, String> {
    let Some(Value::Object(data)) = json_argument(arguments, "data") else {
        return Err("Invalid JSON provided in data parameter.".to_owned());
    };
    let mut fields = Vec::new();
    for (key, value) in data {
        if is_protected(table, &key) {
            continue;
        }
        if !columns.contains(&key) {
            return Err(format!("Unknown field '{key}'. Call describe_resource for the fields."));
        }
        fields.push((key, bound(&value)));
    }
    if fields.is_empty() {
        return Err("No writable fields were given.".to_owned());
    }
    Ok(fields)
}

async fn create(scoped: &Scoped, user: &User, columns: &[String], arguments: &Value) -> laravel::Result<String> {
    let table = scoped.resource.table;
    let mut fields = match writable(table, columns, arguments) {
        Ok(fields) => fields,
        Err(message) => return Ok(message),
    };
    if let Some(message) = write_guard::refusal(table, &fields, user).await? {
        return Ok(message);
    }
    record_hooks::before_create(table, &mut fields, crate::support::app_time::instant());
    if let Some(message) = record_hooks::refused(table, 0, &fields).await? {
        return Ok(message);
    }
    let mut values = Values::new();
    for (column, value) in fields {
        values = values.set(column.as_str(), value);
    }
    if scoped.owned {
        values = values.set("user_id", scoped.user_id);
    }
    if columns.iter().any(|column| column == "created_at") {
        values = values.set("created_at", scoped.now).set("updated_at", scoped.now);
    }
    match db::table(table).insert_get_id(values, "id").await {
        Ok(id) => {
            record_hooks::created(table, id, scoped.now).await?;
            Ok(format!("Created {} #{id} successfully.", scoped.resource.label))
        }
        Err(error) => Ok(format!("The {} couldn't be created: {error}", scoped.resource.label)),
    }
}

async fn update(scoped: &Scoped, user: &User, columns: &[String], arguments: &Value) -> laravel::Result<String> {
    let id = integer(arguments, "id").unwrap_or_default();
    let Some(row) = scoped.find(id).await? else {
        return Ok(format!("{} #{id} not found.", scoped.resource.label));
    };
    let fields = match writable(scoped.resource.table, columns, arguments) {
        Ok(fields) => fields,
        Err(message) => return Ok(message),
    };
    let table = scoped.resource.table;
    if let Some(message) = write_guard::refusal(table, &fields, user).await? {
        return Ok(message);
    }
    if let Some(message) = record_hooks::refused(table, id, &fields).await? {
        return Ok(message);
    }
    let before = record_hooks::before(table, user, id, row).await?;
    let mut values = Values::new();
    for (column, value) in fields {
        values = values.set(column.as_str(), value);
    }
    if columns.iter().any(|column| column == "updated_at") {
        values = values.set("updated_at", scoped.now);
    }
    match db::table(table).filter(col("id").eq(id)).update(values).await {
        Ok(_) => {
            let after = scoped.find(id).await?.unwrap_or_default();
            record_hooks::updated(table, user, id, before, &after, scoped.now).await?;
            Ok(format!("Updated {} #{id} successfully.", scoped.resource.label))
        }
        Err(error) => Ok(format!("{} #{id} couldn't be updated: {error}", scoped.resource.label)),
    }
}

async fn delete(scoped: &Scoped, user: &User, arguments: &Value) -> laravel::Result<String> {
    let id = integer(arguments, "id").unwrap_or_default();
    if scoped.find(id).await?.is_none() {
        return Ok(format!("{} #{id} not found.", scoped.resource.label));
    }
    let table = scoped.resource.table;
    if record_hooks::delete(table, user, id).await? {
        return Ok(format!("Deleted {} #{id} successfully.", scoped.resource.label));
    }
    // The model's `deleting` and `deleted` hooks: the cached guides with its programmes (#1930)
    let cached = if table == "aed_profiles" {
        Some(crate::playlist::output::epg::aed_profile_cache_targets(id).await?)
    } else {
        None
    };
    match db::table(table).filter(col("id").eq(id)).delete().await {
        Ok(_) => {
            if let Some(cached) = cached {
                cached.clear().await?;
            }
            Ok(format!("Deleted {} #{id} successfully.", scoped.resource.label))
        }
        Err(error) => Ok(format!("{} #{id} couldn't be deleted: {error}", scoped.resource.label)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_includes_permissions() {
        let text = listing();
        assert!(text.contains("- playlist_auths: Playlist Auths (create/update/delete)"));
        assert!(text.contains("- channels: Live Channels (update only)"));
        assert!(text.contains("- users: Users (read-only)"));
    }

    #[test]
    fn allowed_keys_match_write_permissions() {
        let create = Kind::Create.allowed_keys();
        let update = Kind::Update.allowed_keys();
        let delete = Kind::Delete.allowed_keys();
        assert_eq!(create, delete);
        assert!(create.contains(&"playlist_auths"));
        assert!(create.contains(&"stream_profiles"));
        assert!(!create.contains(&"channels"));
        assert!(!create.contains(&"users"));
        assert!(update.contains(&"channels"));
        assert!(!update.contains(&"users"));
    }

    #[test]
    fn playlist_auth_password_is_writable_but_user_password_stays_protected() {
        assert!(!is_protected("playlist_auths", "password"));
        assert!(is_protected("users", "password"));
        assert!(is_protected("playlist_auths", "user_id"));
    }
}
