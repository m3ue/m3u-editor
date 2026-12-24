//! An Emby server's Managed Libraries (`EmbyLibraryMappingsRelationManager`): the mappings that
//! publish VOD groups, series categories, custom playlist groups, Dynamic Groups or everything
//! into Emby libraries through the M3U Editor companion plugin, with Publish to Emby (which may
//! create a managed library), their edit form, Reconcile, the Enabled switch and delete.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::{Sometimes, invalid};
use serde_json::{Value, json};

use super::{PATH, find, timezone};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    Action, Choice, Column, Field, Icon, Pagination, Row, Table, TableQuery, Tone, Variant, paginate, toast,
};
use crate::media::emby_managed::{self, Managed};
use crate::models::{EmbyLibraryMapping, MediaServerIntegration, User};
use crate::support::php_cache::CacheLock;
use crate::support::settings::GeneralSettings;
use crate::xtream::library::{
    is_path_within_any_writable_root, is_safe_writable_path, json_column, mapping_revision, redact_summary,
};
use laravel::lang;

const COLLECTION_TYPES: [&str; 2] = ["movies", "tvshows"];
const LIBRARY_TYPES: [&str; 3] = ["movies", "tvshows", "mixed"];
const NEW_LIBRARY: &str = "__new__";

/// `canViewForRecord()`: an Emby server on an admin API key, for a user who may use
/// integrations.
pub(super) fn offered(user: &User, server: &MediaServerIntegration) -> bool {
    server.kind == "emby"
        && !server.uses_user_login()
        && user.has_permission("use_integrations")
        && (user.is_admin || server.user_id == user.id)
}

fn base(server: i64) -> String {
    format!("{PATH}/{server}/emby-libraries")
}

fn mappings(server: i64) -> db::Builder<EmbyLibraryMapping> {
    EmbyLibraryMapping::query().filter(EmbyLibraryMapping::media_server_integration_id.eq(server))
}

pub(super) async fn count(server: i64) -> laravel::Result<i64> {
    Ok(mappings(server).count().await? as i64)
}

async fn managed(server: &MediaServerIntegration) -> laravel::Result<Managed> {
    Managed::find(server.id).await?.or_abort(404)
}

/// The libraries `available_libraries` lists.
fn library<'a>(libraries: &'a [Value], id: Option<&str>) -> Option<&'a Value> {
    let id = id?;
    libraries
        .iter()
        .find(|library| crate::support::json::to_string(&library["id"]) == id)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// `compatibleLibraryPathOptions()`: a library's safe paths inside a companion-writable root.
fn compatible_paths(managed: &Managed, library_id: Option<&str>) -> Vec<String> {
    let libraries = managed.libraries();
    let roots = managed.writable_paths();
    library(&libraries, library_id)
        .and_then(|library| library.get("paths"))
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .take(50)
                .filter_map(Value::as_str)
                .filter(|path| is_safe_writable_path(path) && is_path_within_any_writable_root(path, &roots))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `libraryOptions()`: every movie, TV or mixed library, with its type.
fn library_options(managed: &Managed) -> Vec<(String, String)> {
    managed
        .libraries()
        .iter()
        .filter(|library| {
            library
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| LIBRARY_TYPES.contains(&kind))
        })
        .map(|library| {
            (
                crate::support::json::to_string(&library["id"]),
                format!(
                    "{} ({})",
                    text(library, "name").unwrap_or_else(|| lang::get!("Unnamed library")),
                    text(library, "type").unwrap_or_default()
                ),
            )
        })
        .collect()
}

/// `simpleLibraryOptionsForCollectionType()`: the libraries a publication of this type may go
/// into, with a path the companion can write to.
fn simple_library_options(managed: &Managed, collection_type: &str) -> Vec<Choice> {
    let confirmed_roots = !managed.writable_paths().is_empty();
    managed
        .libraries()
        .iter()
        .filter(|library| {
            let kind = library.get("type").and_then(Value::as_str).unwrap_or_default();
            let id = crate::support::json::to_string(&library["id"]);
            let safe_path = library
                .get("paths")
                .and_then(Value::as_array)
                .is_some_and(|paths| paths.iter().filter_map(Value::as_str).any(is_safe_writable_path));
            LIBRARY_TYPES.contains(&kind)
                && (kind == collection_type || kind == "mixed")
                && if confirmed_roots {
                    !compatible_paths(managed, Some(&id)).is_empty()
                } else {
                    safe_path
                }
        })
        .map(|library| {
            Choice::new(
                &crate::support::json::to_string(&library["id"]),
                &text(library, "name").unwrap_or_else(|| lang::get!("Unnamed library")),
            )
        })
        .collect()
}

#[derive(db::FromRow)]
struct Named {
    id: i64,
    name: Option<String>,
    playlist_name: Option<String>,
}

fn with_playlist(row: &Named) -> String {
    let name = row.name.clone().unwrap_or_default();
    match row.playlist_name.as_deref().filter(|name| !name.is_empty()) {
        Some(playlist) => format!("{name} ({playlist})"),
        None => name,
    }
}

/// The user's VOD groups, series categories or publishable Dynamic Groups (of `dynamic_type`),
/// with their playlist's name, by name.
async fn named_sources(
    user_id: i64,
    kind: &str,
    dynamic_type: Option<&str>,
    search: Option<&str>,
    only: Option<i64>,
    limit: Option<usize>,
) -> laravel::Result<Vec<Named>> {
    let table = match kind {
        "vod_group" => "groups",
        "series_category" => "categories",
        "dynamic_group" => "dynamic_groups",
        _ => return Ok(Vec::new()),
    };
    let mut query = db::table(table)
        .left_join("playlists", col("playlists.id").eq(col(format!("{table}.playlist_id"))))
        .filter(col(format!("{table}.user_id")).eq(user_id));
    match kind {
        "vod_group" => {
            query = query.filter(col("groups.type").eq("vod") & col("groups.deleted_at").is_null());
        }
        "dynamic_group" => {
            // `publishableBy()`
            query = query.filter(
                col("dynamic_groups.enabled").eq(true)
                    & col("dynamic_groups.last_synced_at").is_not_null()
                    & col("playlists.user_id").eq(user_id),
            );
            if let Some(dynamic_type) = dynamic_type {
                query = query.filter(col("dynamic_groups.type").eq(dynamic_type));
            }
        }
        _ => {}
    }
    if let Some(only) = only {
        query = query.filter(col(format!("{table}.id")).eq(only));
    } else if let Some(search) = search.map(str::trim).filter(|search| !search.is_empty()) {
        let search = search.to_lowercase();
        query = query.filter(
            col(format!("{table}.name")).contains(search.as_str()) | col("playlists.name").contains(search.as_str()),
        );
    }
    let mut query = query
        .select([format!("{table}.id"), format!("{table}.name")])
        .add_select([col("playlists.name").alias("playlist_name")])
        .order_by(col(format!("{table}.name")).asc());
    if let Some(limit) = limit {
        query = query.limit(limit as u64);
    }
    query.get::<Named>().await
}

/// A custom playlist's group (movies) or category (TV shows) names (`filterableGroupsQuery()`,
/// `filterableCategoriesQuery()`): its tags on its enabled members, and the provider group or
/// category of those carrying none.
async fn custom_playlist_names(custom_playlist_id: i64, uuid: &str, movies: bool) -> laravel::Result<Vec<String>> {
    let (tag_type, morph, members) = if movies {
        (
            uuid.to_owned(),
            "App\\Models\\Channel",
            db::table("channel_custom_playlist")
                .join(
                    "channels",
                    col("channels.id").eq(col("channel_custom_playlist.channel_id")),
                )
                .filter(
                    col("channel_custom_playlist.custom_playlist_id").eq(custom_playlist_id)
                        & col("channels.enabled").eq(true)
                        & col("channels.is_vod").eq(true),
                )
                .select(["channels.id"]),
        )
    } else {
        (
            format!("{uuid}-category"),
            "App\\Models\\Series",
            db::table("series_custom_playlist")
                .join("series", col("series.id").eq(col("series_custom_playlist.series_id")))
                .filter(
                    col("series_custom_playlist.custom_playlist_id").eq(custom_playlist_id)
                        & col("series.enabled").eq(true),
                )
                .select(["series.id"]),
        )
    };
    let tags: Vec<Value> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(
            col("tags.type").eq(tag_type.as_str())
                & col("taggables.taggable_type").eq(morph)
                & col("taggables.taggable_id").is_in(members.clone()),
        )
        .pluck("tags.name")
        .await?;
    let mut names: Vec<String> = tags
        .iter()
        .filter_map(|name| name.get("en").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let id_column = if movies { "channels.id" } else { "series.id" };
    let untagged = !db::exists(
        db::table("taggables")
            .join("tags", col("tags.id").eq(col("taggables.tag_id")))
            .filter(
                col("taggables.taggable_id").eq(col(id_column))
                    & col("taggables.taggable_type").eq(morph)
                    & col("tags.type").eq(tag_type.as_str()),
            ),
    );
    let fallback: Vec<Option<String>> = if movies {
        db::table("channels")
            .filter(col("channels.id").is_in(members) & col("channels.group").is_not_null() & untagged)
            .pluck("channels.group")
            .await?
    } else {
        db::table("categories")
            .join("series", col("series.category_id").eq(col("categories.id")))
            .filter(col("series.id").is_in(members) & untagged)
            .pluck("categories.name")
            .await?
    };
    names.extend(fallback.into_iter().flatten());
    names.retain(|name| !name.is_empty());
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    Ok(names)
}

#[derive(db::FromRow)]
struct CustomPlaylistRow {
    id: i64,
    uuid: String,
    name: String,
}

async fn custom_playlists(
    user_id: i64,
    search: Option<&str>,
    only: Option<i64>,
) -> laravel::Result<Vec<CustomPlaylistRow>> {
    let mut query = db::table("custom_playlists").filter(col("user_id").eq(user_id));
    if let Some(only) = only {
        query = query.filter(col("id").eq(only));
    } else if let Some(search) = search.map(str::trim).filter(|search| !search.is_empty()) {
        query = query.filter(col("name").contains(search.to_lowercase().as_str()));
    }
    query
        .select(["id", "uuid", "name"])
        .order_by(col("name").asc())
        .limit(50)
        .get::<CustomPlaylistRow>()
        .await
}

/// `encodeSimpleSourceKey()`.
fn source_key(kind: &str, identifier: &str, label: Option<&str>) -> String {
    match kind {
        "vod_group" => format!("vod:{identifier}"),
        "series_category" => format!("series_category:{identifier}"),
        "dynamic_group" => format!("dynamic_group:{identifier}"),
        _ => format!(
            "custom_playlist:{identifier}:{}",
            crate::support::url::rawurlencode(label.unwrap_or_default())
        ),
    }
}

/// `simpleBulkSourceDescriptions()`: the sources already published to a library of this type.
async fn published_keys(server: i64, collection_type: &str) -> laravel::Result<Vec<String>> {
    let expected = if collection_type == "movies" {
        "vod_group"
    } else {
        "series_category"
    };
    Ok(mappings(server)
        .filter(
            EmbyLibraryMapping::collection_type.eq(collection_type)
                & EmbyLibraryMapping::source_kind.is_in([expected, "dynamic_group", "custom_playlist_group", "all"]),
        )
        .get()
        .await?
        .into_iter()
        .map(|mapping| {
            if mapping.source_kind == "all" {
                format!("all:{collection_type}")
            } else {
                source_key(
                    &mapping.source_kind,
                    &mapping.source_identifier,
                    Some(&mapping.source_label),
                )
            }
        })
        .collect())
}

/// `simpleBulkSourceOptions()`: the groups (or categories), Dynamic Groups and custom playlist
/// groups a publication of this type may pick, less those already published.
async fn bulk_source_options(server: &MediaServerIntegration, collection_type: &str) -> laravel::Result<Vec<Choice>> {
    let movies = collection_type == "movies";
    let kind = if movies { "vod_group" } else { "series_category" };
    let mut options: Vec<Choice> = named_sources(server.user_id, kind, None, None, None, None)
        .await?
        .iter()
        .map(|row| Choice::new(&source_key(kind, &row.id.to_string(), None), &with_playlist(row)))
        .collect();
    if crate::config::editor().tmdb_dynamic_groups_enabled() {
        let dynamic_type = if movies { "vod" } else { "series" };
        options.extend(
            named_sources(server.user_id, "dynamic_group", Some(dynamic_type), None, None, None)
                .await?
                .iter()
                .map(|row| {
                    Choice::new(
                        &source_key("dynamic_group", &row.id.to_string(), None),
                        &with_playlist(row),
                    )
                }),
        );
    }
    let playlists: Vec<CustomPlaylistRow> = db::table("custom_playlists")
        .filter(col("user_id").eq(server.user_id))
        .select(["id", "uuid", "name"])
        .order_by(col("name").asc())
        .get()
        .await?;
    for playlist in playlists {
        for label in custom_playlist_names(playlist.id, &playlist.uuid, movies).await? {
            options.push(Choice::new(
                &source_key("custom_playlist_group", &playlist.id.to_string(), Some(&label)),
                &format!("{}: {label}", playlist.name),
            ));
        }
    }
    let published = published_keys(server.id, collection_type).await?;
    options.retain(|option| !published.contains(&option.value));
    Ok(options)
}

/// The Managed Libraries table.
pub(super) async fn table(server: &MediaServerIntegration, query: &TableQuery) -> laravel::Result<Table> {
    let base = base(server.id);
    let (records, sort, pagination): (Vec<EmbyLibraryMapping>, _, Pagination) = paginate(
        mappings(server.id),
        query,
        &["source_label", "target_library_name"],
        &["source_label"],
        "id",
    )
    .await?;
    let managed = managed(server).await?;
    let now = Timestamp::now();
    let timezone = timezone().await?;
    let libraries = library_options(&managed);
    let mut rows = Vec::with_capacity(records.len());
    for mapping in &records {
        let options = &mapping.options;
        let option = |key: &str| options.get(key).cloned().unwrap_or(Value::Null);
        let row = Row::new(mapping.id.to_string())
            .cell("source_label", mapping.source_label.clone())
            .cell("target_library_name", mapping.target_library_name.clone())
            .cell("collection_type", mapping.collection_type.clone())
            .cell(
                "output_path",
                crate::support::strings::str_limit(&mapping.output_path, 40),
            )
            .tooltip("output_path", mapping.output_path.clone())
            .cell("enabled", mapping.enabled)
            .cell("status", mapping.status.clone())
            .tooltip(
                "status",
                mapping
                    .status_summary
                    .clone()
                    .filter(|summary| !summary.is_empty())
                    .unwrap_or_else(|| crate::support::strings::headline(&mapping.status)),
            )
            .cell(
                "last_applied_revision",
                mapping.last_applied_revision.as_deref().map_or_else(
                    || lang::get!("Not applied"),
                    |revision| crate::support::strings::str_limit(revision, 12),
                ),
            )
            .cell(
                "last_success_at",
                mapping
                    .last_success_at
                    .map_or_else(|| lang::get!("Never"), |at| since(at, now, &timezone)),
            )
            .cell("is_managed", if mapping.is_managed { "yes" } else { "no" })
            .tooltip(
                "is_managed",
                lang::get!(if mapping.is_managed {
                    "This library is managed by m3u-editor."
                } else {
                    "This is an existing Emby library."
                }),
            )
            .cell(
                "error_summary",
                mapping.error_summary.as_deref().map_or_else(
                    || lang::get!("None"),
                    |error| crate::support::strings::str_limit(error, 50),
                ),
            )
            .actions(&["reconcile", "edit", "delete"])
            .value("enabled", mapping.enabled)
            .value("destination_mode", if mapping.is_managed { "new" } else { "existing" })
            .value("target_library_id", mapping.target_library_id.clone())
            .value("target_library_name", mapping.target_library_name.clone())
            .value("collection_type", mapping.collection_type.clone())
            .value("output_path", mapping.output_path.clone())
            .value("source_kind", mapping.source_kind.clone())
            .value("source_identifier", vec![mapping.source_identifier.clone()])
            .value("source_label", mapping.source_label.clone())
            .value("naming", option("naming"))
            .value("cleanup", option("cleanup"))
            .value("nfo", option("nfo"))
            .value("versions", option("versions"))
            .value("refresh", option("refresh"))
            .action(edit_action(&base, &libraries, &managed, Some(mapping), server).await?);
        rows.push(row);
    }

    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("source_label", "Source").sortable(),
            Column::text("target_library_name", "Emby library"),
            Column::badge("collection_type", "Type"),
            Column::text("output_path", "Output path"),
            Column::toggle("enabled", "Enabled", format!("{base}/{{key}}/flags"))
                .tooltip("Enable or disable publishing this mapping."),
            Column::badge("status", "Status").colors(&[
                ("synced", Tone::Success),
                ("failed", Tone::Danger),
                ("drifted", Tone::Danger),
                ("pending", Tone::Warning),
                ("planned", Tone::Warning),
                ("cleanup_pending", Tone::Danger),
            ]),
            Column::text("last_applied_revision", "Applied revision"),
            Column::text("last_success_at", "Last success"),
            Column::icon(
                "is_managed",
                "Managed",
                &[
                    ("yes", Icon::CircleCheck, Tone::Success),
                    ("no", Icon::CircleX, Tone::Danger),
                ],
            ),
            Column::text("error_summary", "Last error"),
        ],
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::link(
                "download_m3u_emby_plugin",
                "Get m3u-editor for Emby",
                "https://github.com/Serph91P/m3u-editor-for-emby",
            )
            .icon(Icon::ExternalLink)
            .variant(Variant::Outline),
            publish_action(server, &managed).await?,
        ],
        row_actions: vec![
            Action::post("reconcile", "Reconcile", format!("{base}/{{key}}/reconcile"))
                .icon(Icon::RefreshCw)
                .icon_only()
                .confirm(
                    "Reconcile",
                    Some("Reconcile the published library with Emby"),
                    "Confirm",
                ),
            edit_action(&base, &libraries, &managed, None, server).await?,
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon_only()
                .confirm("Delete this mapping", None, "Delete"),
        ],
        bulk_actions: vec![
            Action::post("delete", "Delete selected", format!("{base}/delete"))
                .icon(Icon::Trash2)
                .variant(Variant::Destructive)
                .confirm("Delete selected", None, "Delete"),
        ],
        empty: "No managed libraries".to_owned(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
    })
}

/// "Publish to Emby" (`CreateAction`): what to publish, from which sources, into which library.
async fn publish_action(server: &MediaServerIntegration, managed: &Managed) -> laravel::Result<Action> {
    let mut sources = Field::checkboxes("sources", "Movie groups", Vec::new())
        .label_when("publication_type", "tvshows", "Series categories")
        .bulk_toggleable()
        .hidden_when_all(&[("publish_all", json!(true))])
        .column_span_full();
    let mut destination = Field::select("destination", "Emby library", Vec::<(String, String)>::new());
    let mut publish_all = Field::toggle("publish_all", "Publish all eligible items as one source")
        .help("Leave this off to create one managed mapping and subfolder per selected group or category.");
    for collection_type in COLLECTION_TYPES {
        sources = sources.options_when(
            "publication_type",
            collection_type,
            bulk_source_options(server, collection_type).await?,
        );
        let mut libraries = vec![Choice::new(NEW_LIBRARY, &lang::get!("Create a new library"))];
        libraries.extend(simple_library_options(managed, collection_type));
        destination = destination.options_when("publication_type", collection_type, libraries);
        if published_keys(server.id, collection_type)
            .await?
            .contains(&format!("all:{collection_type}"))
        {
            publish_all = publish_all
                .disabled_when("publication_type", collection_type)
                .help_when_all(&[("publication_type", json!(collection_type))], "Already published");
        }
    }
    Ok(Action::post("publish", "Publish to Emby", base(server.id))
        .icon(Icon::Plus)
        .confirm("Publish to Emby", None, "Publish to Emby")
        .field(
            Field::buttons(
                "publication_type",
                "What do you want to publish?",
                vec![
                    Choice::new("movies", &lang::get!("Movies")).icon(Icon::Film),
                    Choice::new("tvshows", &lang::get!("TV shows")).icon(Icon::Tv),
                ],
            )
            .default("movies")
            .sets_on_change(
                None,
                &[
                    ("sources", json!([])),
                    ("publish_all", json!(false)),
                    ("destination", Value::Null),
                    ("new_library_name", Value::Null),
                ],
            ),
        )
        .field(publish_all.sets_on_change(None, &[("sources", json!([]))]))
        .field(sources)
        .field(destination)
        .field(Field::text("new_library_name", "Library name").visible_when_equals("destination", NEW_LIBRARY))
        .rules_from::<PublishForm>())
}

/// The edit form (`EditAction`): the mapping's library, source and publishing options. `None`
/// draws it for the table; a mapping's own draws its picked source's label.
async fn edit_action(
    base: &str,
    libraries: &[(String, String)],
    managed: &Managed,
    mapping: Option<&EmbyLibraryMapping>,
    server: &MediaServerIntegration,
) -> laravel::Result<Action> {
    let mixed: Vec<String> = managed
        .libraries()
        .iter()
        .filter(|library| library.get("type").and_then(Value::as_str) == Some("mixed"))
        .map(|library| crate::support::json::to_string(&library["id"]))
        .collect();
    let mut source_labels = BTreeMap::new();
    if let Some(mapping) = mapping
        && let Some(label) = source_option_label(server, &mapping.source_kind, &mapping.source_identifier).await?
    {
        source_labels.insert(mapping.source_identifier.clone(), label);
    }
    let mut source_kinds = vec![
        ("vod_group".to_owned(), lang::get!("VOD group")),
        ("series_category".to_owned(), lang::get!("Series category")),
    ];
    if crate::config::editor().tmdb_dynamic_groups_enabled()
        || mapping.is_some_and(|mapping| mapping.source_kind == "dynamic_group")
    {
        source_kinds.push(("dynamic_group".to_owned(), lang::get!("Dynamic Group")));
    }
    source_kinds.push(("custom_playlist_group".to_owned(), lang::get!("Custom playlist group")));
    source_kinds.push(("all".to_owned(), lang::get!("All eligible items")));
    let types = vec![
        ("movies".to_owned(), lang::get!("Movies")),
        ("tvshows".to_owned(), lang::get!("TV shows")),
    ];
    Ok(Action::put("edit", "Edit", format!("{base}/{{key}}"))
        .icon(Icon::Pencil)
        .icon_only()
        .confirm("Edit this mapping", None, "Save changes")
        .field(Field::toggle("enabled", "Enabled").on())
        .field(
            Field::buttons(
                "destination_mode",
                "Destination",
                vec![
                    Choice::new("existing", &lang::get!("Use an existing Emby library")).icon(Icon::Check),
                    Choice::new("new", &lang::get!("Create a managed Emby library")).icon(Icon::Plus),
                ],
            )
            .info("Existing libraries keep their Emby name, type, and management settings.")
            .help("Choose whether m3u-editor should use an existing library or create and manage a new one.")
            .sets_on_change(
                None,
                &[
                    ("output_path", Value::Null),
                    ("target_library_id", Value::Null),
                    ("collection_type", Value::Null),
                ],
            ),
        )
        .field(
            Field::select("target_library_id", "Existing library", libraries.to_vec())
                .visible_when_equals("destination_mode", "existing")
                .help("Choose the Emby library that will receive the published files. Its name and type are set automatically.")
                .sets_on_change(None, &[("output_path", Value::Null)]),
        )
        .field(
            Field::text("target_library_name", "Library name")
                .visible_when_equals("destination_mode", "new")
                .info("Choose a clear, unique name that does not conflict with another Emby library.")
                .help("This is the name m3u-editor will use when it creates the Emby library."),
        )
        .field(
            Field::select("collection_type", "Library type", types)
                .label_when("destination_mode", "existing", "Content type")
                .visible_when_equals("target_library_id", json!(mixed))
                .help_when_all(
                    &[("destination_mode", json!("existing"))],
                    "This Mixed Content library holds both. Choose what this mapping publishes.",
                ),
        )
        .field(
            Field::callout(
                "managed_note",
                None,
                lang::get!("The Emby companion writes STRM and NFO files to this destination. m3u-editor then creates and manages the Emby library."),
                Tone::Info,
            )
            .visible_when_equals("destination_mode", "new"),
        )
        .field(
            Field::select("output_path", "Companion output path", Vec::<(String, String)>::new())
                .label_when("destination_mode", "existing", "Compatible library path")
                .options_from(format!("{}/paths", self::base(server.id)), &["destination_mode", "target_library_id"])
                .info("The companion writes STRM and NFO files here; m3u-editor never resolves this path on its own host.")
                .help("The companion confirmed that it can write managed files to these destinations.")
                .help_when_all(
                    &[("destination_mode", json!("existing"))],
                    "Only Emby library paths inside a companion-confirmed writable root are available.",
                ),
        )
        .field(
            Field::select("source_kind", "Source type", source_kinds)
                .info("The source controls which eligible movies or TV shows are included.")
                .help("Choose the m3u-editor content to publish into this Emby library.")
                .sets_on_change(None, &[("source_identifier", json!([])), ("source_label", Value::Null)]),
        )
        .field(
            Field::search_select(
                "source_identifier",
                "Source",
                format!("{}/sources", self::base(server.id)),
                &["source_kind", "collection_type"],
                source_labels,
            )
            .single()
            .hidden_when_all(&[("source_kind", json!("all"))])
            .info("Only content owned by this integration user is available.")
            .help("Choose the specific source whose eligible items should be published."),
        )
        .field(
            Field::select("source_label", "Mapped group", Vec::<(String, String)>::new())
                .options_from(
                    format!("{}/labels", self::base(server.id)),
                    &["source_kind", "source_identifier", "collection_type"],
                )
                .visible_when_equals("source_kind", "custom_playlist_group")
                .help("Choose the specific group or category within the custom playlist to publish."),
        )
        .field(
            Field::select(
                "naming",
                "Naming",
                vec![
                    ("media-year".to_owned(), lang::get!("Title and year")),
                    ("title".to_owned(), lang::get!("Title only")),
                ],
            )
            .info("Including the year helps Emby match titles that share the same name.")
            .help("Choose how published files are named."),
        )
        .field(
            Field::select(
                "cleanup",
                "Cleanup",
                vec![
                    ("replace".to_owned(), lang::get!("Replace stale managed files")),
                    ("keep".to_owned(), lang::get!("Keep stale managed files")),
                    ("disabled".to_owned(), lang::get!("Do not clean up files")),
                ],
            )
            .info("Cleanup affects only files managed for this mapping.")
            .help("Choose what happens to managed files that are no longer in this source."),
        )
        .field(
            Field::toggle("nfo", "Publish local NFO")
                .info("NFO files help Emby identify titles and retain m3u-editor metadata.")
                .help("Write local metadata files alongside each STRM file."),
        )
        .field(
            Field::toggle("versions", "Publish visible versions")
                .info("Versions let Emby present multiple streams for the same title.")
                .help("Keep distinct visible versions when the source contains multiple variants."),
        )
        .field(
            Field::toggle("refresh", "Refresh Emby after successful sync")
                .info("Disable this only if Emby scans the destination on its own schedule.")
                .help("Ask Emby to scan the library after the companion finishes writing files."),
        )
        .rules_from::<EditForm>())
}

/// The label `getOptionLabelUsing()` shows for a picked source.
async fn source_option_label(
    server: &MediaServerIntegration,
    kind: &str,
    identifier: &str,
) -> laravel::Result<Option<String>> {
    if kind == "all" {
        return Ok(Some(lang::get!("All eligible items")));
    }
    let Ok(id) = identifier.parse::<i64>() else {
        return Ok(None);
    };
    if kind == "custom_playlist_group" {
        return Ok(custom_playlists(server.user_id, None, Some(id))
            .await?
            .into_iter()
            .next()
            .map(|playlist| playlist.name));
    }
    Ok(named_sources(server.user_id, kind, None, None, Some(id), Some(1))
        .await?
        .first()
        .map(with_playlist))
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct SourceSearch {
    search: Option<String>,
    source_kind: Option<Vec<String>>,
    collection_type: Option<Vec<String>>,
}

fn first(values: &Option<Vec<String>>) -> Option<&str> {
    values.as_ref().and_then(|values| values.first()).map(String::as_str)
}

/// The Source select's search (`sourceSearchOptions()`): at most 50, a group's or category's
/// labeled with its playlist.
pub async fn sources(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<SourceSearch>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let server = find(&user, id).await?;
    let search = query.search.as_deref();
    let choices = match first(&query.source_kind) {
        Some("all") => vec![Choice::new("*", &lang::get!("All eligible items"))],
        Some("custom_playlist_group") => custom_playlists(server.user_id, search, None)
            .await?
            .into_iter()
            .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
            .collect(),
        Some(kind @ ("vod_group" | "series_category" | "dynamic_group")) => {
            let dynamic_type = match first(&query.collection_type) {
                Some("movies") => Some("vod"),
                Some("tvshows") => Some("series"),
                _ => None,
            };
            named_sources(server.user_id, kind, dynamic_type, search, None, Some(50))
                .await?
                .iter()
                .map(|row| Choice::new(&row.id.to_string(), &with_playlist(row)))
                .collect()
        }
        _ => Vec::new(),
    };
    Ok(Json(choices))
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct LabelQuery {
    source_kind: Option<String>,
    source_identifier: Option<String>,
    collection_type: Option<String>,
}

/// `sourceLabelOptions()` for a custom playlist: its groups (movies) or categories (TV shows).
pub async fn labels(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<LabelQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let server = find(&user, id).await?;
    let collection_type = query.collection_type.as_deref().unwrap_or_default();
    let identifier = query.source_identifier.as_deref().and_then(|id| id.parse::<i64>().ok());
    if query.source_kind.as_deref() != Some("custom_playlist_group") || !COLLECTION_TYPES.contains(&collection_type) {
        return Ok(Json(Vec::new()));
    }
    let Some(playlist) = custom_playlists(server.user_id, None, identifier.or(Some(0)))
        .await?
        .into_iter()
        .next()
    else {
        return Ok(Json(Vec::new()));
    };
    Ok(Json(
        custom_playlist_names(playlist.id, &playlist.uuid, collection_type == "movies")
            .await?
            .into_iter()
            .map(|name| Choice::new(&name, &name))
            .collect(),
    ))
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct PathQuery {
    destination_mode: Option<String>,
    target_library_id: Option<String>,
}

/// `outputPathOptions()`: an existing library's compatible paths, else the companion's
/// writable roots.
pub async fn paths(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<PathQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    let server = find(&user, id).await?;
    let managed = managed(&server).await?;
    let paths = if query.destination_mode.as_deref() == Some("existing") {
        compatible_paths(&managed, query.target_library_id.as_deref())
    } else {
        managed.writable_paths()
    };
    Ok(Json(paths.iter().map(|path| Choice::new(path, path)).collect()))
}

/// A validation error on `field`, sent as a toast too (it may be on a hidden field).
fn fail<T>(field: &str, message: String) -> laravel::Result<T> {
    toast("error", &message, None)?;
    invalid!(field.to_owned() => message);
}

/// A source to publish: `resolveSimpleSource()`'s answer.
struct Source {
    kind: String,
    identifier: String,
    label: String,
    collection_type: Option<String>,
}

#[laravel::input]
#[validate(anyone)]
pub struct PublishForm {
    #[validate(required, label = "What do you want to publish?")]
    publication_type: Option<String>,
    #[serde(default)]
    publish_all: bool,
    #[serde(default)]
    sources: Vec<String>,
    #[validate(required, label = "Emby library")]
    destination: Option<String>,
    #[validate(required_if(destination, "__new__").message("The :attribute field is required."), label = "Library name")]
    new_library_name: Option<String>,
}

/// `resolveSimpleSource()`.
async fn resolve_source(server: &MediaServerIntegration, key: &str, publication_type: &str) -> laravel::Result<Source> {
    let mut parts = key.splitn(3, ':');
    let (kind, identifier, label) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next(),
    );
    if kind == "all" && COLLECTION_TYPES.contains(&identifier) {
        return Ok(Source {
            kind: "all".into(),
            identifier: "*".into(),
            label: lang::get!("All eligible items"),
            collection_type: Some(identifier.to_owned()),
        });
    }
    let unavailable = || fail::<Source>("sources", lang::get!("Choose an available source."));
    let Ok(id) = identifier.parse::<i64>() else {
        return unavailable();
    };
    let (source_kind, collection_type, name) = match kind {
        "vod" | "series_category" => {
            let source_kind = if kind == "vod" { "vod_group" } else { "series_category" };
            let Some(row) = named_sources(server.user_id, source_kind, None, None, Some(id), Some(1))
                .await?
                .into_iter()
                .next()
            else {
                return unavailable();
            };
            let collection_type = if kind == "vod" { "movies" } else { "tvshows" };
            (
                source_kind,
                Some(collection_type.to_owned()),
                row.name.unwrap_or_default(),
            )
        }
        "dynamic_group" if crate::config::editor().tmdb_dynamic_groups_enabled() => {
            let dynamic_type = if publication_type == "movies" { "vod" } else { "series" };
            let Some(row) = named_sources(
                server.user_id,
                "dynamic_group",
                Some(dynamic_type),
                None,
                Some(id),
                Some(1),
            )
            .await?
            .into_iter()
            .next() else {
                return unavailable();
            };
            let collection_type = if dynamic_type == "vod" { "movies" } else { "tvshows" };
            (
                "dynamic_group",
                Some(collection_type.to_owned()),
                row.name.unwrap_or_default(),
            )
        }
        "custom_playlist" => {
            if custom_playlists(server.user_id, None, Some(id)).await?.is_empty() {
                return unavailable();
            }
            let label = rawurldecode(label.unwrap_or_default());
            ("custom_playlist_group", None, label)
        }
        _ => return unavailable(),
    };
    Ok(Source {
        kind: source_kind.to_owned(),
        identifier: id.to_string(),
        label: name,
        collection_type,
    })
}

/// `managedSourcePath()`: the source's own folder under the library's.
fn managed_source_path(root: &str, source: &Source) -> String {
    use sha2::{Digest, Sha256};
    let separator = if root.contains('\\') { '\\' } else { '/' };
    let mut slug = crate::support::strings::slug(&source.label);
    if slug.is_empty() {
        slug = "source".to_owned();
    }
    let slug: String = slug.chars().take(80).collect();
    let identity = format!("{}\0{}\0{}", source.kind, source.identifier, source.label);
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}{separator}{slug}-{}",
        root.trim_end_matches(['/', '\\']),
        &hash[..10]
    )
}

struct Destination {
    library_id: Option<String>,
    name: String,
    collection_type: String,
    path: String,
    managed: bool,
    pending: bool,
    intent_ids: Vec<i64>,
}

fn mapping_values(server: &MediaServerIntegration, source: &Source, destination: &Destination, path: &str) -> Values {
    Values::new()
        .set("media_server_integration_id", server.id)
        .set("user_id", server.user_id)
        .set("enabled", true)
        .set("source_kind", source.kind.as_str())
        .set("source_identifier", source.identifier.as_str())
        .set("source_label", source.label.as_str())
        .set("target_library_id", destination.library_id.clone())
        .set("target_library_name", destination.name.as_str())
        .set("collection_type", destination.collection_type.as_str())
        .set("output_path", path)
        .set("is_managed", destination.managed)
        .set("options", emby_managed::default_options())
}

/// `resolveSimpleDestination()`.
async fn resolve_destination(
    server: &MediaServerIntegration,
    managed: &Managed,
    input: &PublishForm,
    source_type: Option<&str>,
    sources: &[Source],
) -> laravel::Result<Destination> {
    let destination = input.destination.clone().unwrap_or_default();
    let compatible = || fail::<Destination>("destination", lang::get!("Choose a compatible Emby library."));
    if destination != NEW_LIBRARY {
        let libraries = managed.libraries();
        let Some(library) = library(&libraries, Some(&destination)) else {
            return compatible();
        };
        let library_type = text(library, "type").unwrap_or_default();
        let paths = compatible_paths(managed, Some(&destination));
        let Some(name) = text(library, "name") else {
            return compatible();
        };
        if !LIBRARY_TYPES.contains(&library_type.as_str())
            || source_type.is_some_and(|kind| library_type != "mixed" && kind != library_type)
            || paths.is_empty()
        {
            return compatible();
        }
        let collection_type = if library_type == "mixed" {
            source_type.map(str::to_owned)
        } else {
            Some(library_type)
        };
        let Some(collection_type) = collection_type.filter(|kind| COLLECTION_TYPES.contains(&kind.as_str())) else {
            return compatible();
        };
        return Ok(Destination {
            library_id: Some(destination),
            name,
            collection_type,
            path: paths[0].clone(),
            managed: false,
            pending: false,
            intent_ids: Vec::new(),
        });
    }

    let name = input
        .new_library_name
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let collection_type = source_type.unwrap_or_default().to_owned();
    let root = managed.setup.emby_managed_setup_root.clone().unwrap_or_default();
    if name.is_empty()
        || name.chars().count() > 255
        || !COLLECTION_TYPES.contains(&collection_type.as_str())
        || !is_safe_writable_path(&root)
    {
        return fail("destination", lang::get!("Choose a valid new Emby library."));
    }
    let same_library = || {
        mappings(server.id).filter(
            EmbyLibraryMapping::is_managed.eq(true)
                & EmbyLibraryMapping::target_library_name.eq(name.as_str())
                & EmbyLibraryMapping::collection_type.eq(collection_type.as_str()),
        )
    };
    if same_library()
        .filter(EmbyLibraryMapping::status.eq("cleanup_pending"))
        .exists()
        .await?
    {
        return fail(
            "destination",
            lang::get!("Managed library cleanup is pending. Retry after cleanup completes."),
        );
    }
    let prepared = emby_managed::prepare_library(managed, &name, &collection_type).await?;
    let Some(path) = prepared.path.clone().filter(|_| prepared.success) else {
        return fail("destination", lang::get!(&prepared.message));
    };
    let known_library_id: Option<String> = same_library()
        .filter(EmbyLibraryMapping::target_library_id.is_not_null())
        .first()
        .await?
        .and_then(|mapping| mapping.target_library_id);
    let create_was_requested = known_library_id.is_some()
        || same_library()
            .filter(EmbyLibraryMapping::library_create_requested_at.is_not_null())
            .exists()
            .await?;

    // `persistManagedCreateIntents()`
    let subfolders = sources.len() > 1 || sources[0].kind != "all";
    let now = fresh_timestamp().await?;
    let pending_destination = Destination {
        library_id: None,
        name: name.clone(),
        collection_type: collection_type.clone(),
        path: path.clone(),
        managed: true,
        pending: true,
        intent_ids: Vec::new(),
    };
    let mut intent_ids = Vec::new();
    for source in sources {
        let mapping_path = if subfolders {
            managed_source_path(&path, source)
        } else {
            path.clone()
        };
        intent_ids.push(
            db::table("emby_library_mappings")
                .insert_get_id(
                    mapping_values(server, source, &pending_destination, &mapping_path)
                        .set(
                            "uuid",
                            crate::support::strings::ordered_uuid(crate::support::app_time::instant()),
                        )
                        .set("library_create_requested_at", now)
                        .set("status", "pending")
                        .set("status_summary", lang::get!("Pending"))
                        .set("created_at", now)
                        .set("updated_at", now),
                    "id",
                )
                .await?,
        );
    }

    let result = emby_managed::create_library(
        managed,
        &name,
        &collection_type,
        std::slice::from_ref(&path),
        known_library_id.as_deref(),
        !create_was_requested,
    )
    .await;
    let library_id = result
        .library
        .as_ref()
        .and_then(|library| library.get("id"))
        .map(crate::support::json::to_string)
        .filter(|id| !id.is_empty());
    let ambiguous = !result.success && result.created;
    if !result.success && !ambiguous {
        let original = redact_summary(Some(&result.message));
        mappings(server.id)
            .filter(EmbyLibraryMapping::id.is_in(intent_ids.clone()))
            .update_values(
                Values::new()
                    .set("status", "cleanup_pending")
                    .set("status_summary", lang::get!("Pending"))
                    .set("error_summary", original)
                    .set("updated_at", now),
            )
            .await?;
        let aborted = emby_managed::abort_library(managed, &prepared.operation_id, &path).await?;
        let message = if aborted.success {
            mappings(server.id)
                .filter(EmbyLibraryMapping::id.is_in(intent_ids.clone()))
                .delete()
                .await?;
            "Emby could not create the managed library. Retry after checking the companion version and administrator credential."
        } else {
            "Emby could not create the managed library. Retry after checking the companion version and administrator credential. Companion cleanup is still pending and will be retried with the same operation."
        };
        return fail("destination", lang::get!(message));
    }
    let committed = match &library_id {
        Some(_) => {
            emby_managed::commit_library(managed, &prepared.operation_id, &path)
                .await?
                .success
        }
        None => false,
    };
    Ok(Destination {
        pending: library_id.is_none() || !committed,
        library_id,
        name,
        collection_type,
        path,
        managed: true,
        intent_ids,
    })
}

/// `publish()`: the sources' mappings, each planned for the companion's next sync (or pending
/// while Emby creates the library). One publication per integration at a time.
pub async fn publish(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<PublishForm>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    if !offered(&user, &server) {
        laravel::abort_if(true, 403)?;
    }
    let Some(lock) = CacheLock::block(&format!("emby-publish:{}", server.id), 900, 1).await else {
        return fail(
            "destination",
            lang::get!("Another Emby publication is already in progress. Retry when it finishes."),
        );
    };
    let published = publish_locked(&server, &input).await;
    lock.release().await;
    published?;
    toast("success", "Created", None)?;
    Ok(Redirect::back())
}

async fn publish_locked(server: &MediaServerIntegration, input: &PublishForm) -> laravel::Result<()> {
    let server = server.clone();
    let managed = managed(&server).await?;

    // `resolveSimpleSources()`
    let publication_type = input
        .publication_type
        .clone()
        .filter(|kind| COLLECTION_TYPES.contains(&kind.as_str()));
    let sources = if input.publish_all {
        let Some(kind) = &publication_type else {
            return fail("publication_type", lang::get!("Choose movies or TV shows."));
        };
        vec![resolve_source(&server, &format!("all:{kind}"), kind).await?]
    } else {
        let mut keys: Vec<String> = Vec::new();
        for key in input.sources.iter().filter(|key| !key.is_empty()) {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        if keys.is_empty() {
            return fail("sources", lang::get!("Choose at least one group or category."));
        }
        let mut sources = Vec::with_capacity(keys.len());
        for key in &keys {
            sources.push(resolve_source(&server, key, publication_type.as_deref().unwrap_or_default()).await?);
        }
        sources
    };
    let Some(collection_type) = publication_type else {
        return fail("destination", lang::get!("Choose a compatible Emby library."));
    };
    let existing: Vec<String> = mappings(server.id)
        .filter(EmbyLibraryMapping::collection_type.eq(collection_type.as_str()))
        .get()
        .await?
        .into_iter()
        .map(|mapping| {
            format!(
                "{}\0{}\0{}",
                mapping.source_kind, mapping.source_identifier, mapping.source_label
            )
        })
        .collect();
    for source in &sources {
        if source
            .collection_type
            .as_deref()
            .is_some_and(|kind| kind != collection_type)
        {
            return fail(
                "sources",
                lang::get!("Choose sources that match the selected library type."),
            );
        }
        if source.kind == "custom_playlist_group" {
            let playlist = custom_playlists(server.user_id, None, source.identifier.parse().ok())
                .await?
                .into_iter()
                .next();
            let valid = match playlist {
                Some(playlist) => custom_playlist_names(playlist.id, &playlist.uuid, collection_type == "movies")
                    .await?
                    .contains(&source.label),
                None => false,
            };
            if !valid {
                return fail(
                    "sources",
                    lang::get!("Choose an available group or category from this Custom Playlist."),
                );
            }
        }
        if existing.contains(&format!("{}\0{}\0{}", source.kind, source.identifier, source.label)) {
            return fail(
                "sources",
                lang::get!("This source is already published to an Emby library of this type."),
            );
        }
    }

    let setup = emby_managed::setup(&managed).await?;
    if !setup.success {
        return fail("destination", lang::get!(&setup.message));
    }
    // The setup may have stored a new managed root
    let managed = self::managed(&server).await?;
    let destination = resolve_destination(&server, &managed, input, Some(&collection_type), &sources).await?;

    // An existing library's root is never wholly the editor's, so each source gets its own
    // folder there; only a new managed library may hold a single "all" source at its root
    let subfolders = !destination.managed || sources.len() > 1 || sources[0].kind != "all";
    let settings = GeneralSettings::load().await?;
    let now = fresh_timestamp().await?;
    for (index, source) in sources.iter().enumerate() {
        let path = if subfolders {
            managed_source_path(&destination.path, source)
        } else {
            destination.path.clone()
        };
        let values = mapping_values(&server, source, &destination, &path).set("status", "idle");
        let mapping_id = match destination.intent_ids.get(index) {
            Some(intent) => {
                mappings(server.id)
                    .filter(EmbyLibraryMapping::id.eq(*intent))
                    .update_values(values)
                    .await?;
                *intent
            }
            None => {
                db::table("emby_library_mappings")
                    .insert_get_id(
                        values
                            .set(
                                "uuid",
                                crate::support::strings::ordered_uuid(crate::support::app_time::instant()),
                            )
                            .set("created_at", now)
                            .set("updated_at", now),
                        "id",
                    )
                    .await?
            }
        };
        let row = mappings(server.id).filter(EmbyLibraryMapping::id.eq(mapping_id));
        if destination.pending {
            let requested = row
                .clone()
                .first()
                .await?
                .and_then(|mapping| mapping.library_create_requested_at);
            row.update_values(
                Values::new()
                    .set("library_create_requested_at", requested.unwrap_or(now))
                    .set("last_planned_revision", None::<String>)
                    .set("status", "pending")
                    .set("status_summary", lang::get!("Pending"))
                    .set("error_summary", None::<String>),
            )
            .await?;
        } else {
            let mapping = row.clone().first().await?.or_abort(404)?;
            let revision = mapping_revision(&mapping, &settings).await?;
            row.update_values(
                Values::new()
                    .set("library_create_requested_at", None::<Timestamp>)
                    .set("last_planned_revision", revision)
                    .set("status", "planned")
                    .set("status_summary", lang::get!("Revision planned for companion sync."))
                    .set("error_summary", None::<String>),
            )
            .await?;
        }
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct EditForm {
    #[serde(default)]
    enabled: bool,
    #[validate(required, label = "Destination")]
    destination_mode: Option<String>,
    #[validate(required_if(destination_mode, "existing").message("The :attribute field is required."), label = "Existing library")]
    target_library_id: Option<String>,
    #[validate(required_if(destination_mode, "new").message("The :attribute field is required."), label = "Library name")]
    target_library_name: Option<String>,
    // Required while drawn (a Mixed Content library's); otherwise the library's own
    #[validate(required, label = "Library type")]
    collection_type: Sometimes<Option<String>>,
    output_path: Option<String>,
    #[validate(required, label = "Source type")]
    source_kind: Option<String>,
    #[serde(default)]
    #[validate(required_unless(source_kind, "all").message("The :attribute field is required."), label = "Source")]
    source_identifier: Vec<String>,
    #[validate(required_if(source_kind, "custom_playlist_group").message("The :attribute field is required."), label = "Mapped group")]
    source_label: Option<String>,
    // Required when sent; a request without them keeps the defaults
    #[validate(required, label = "Naming")]
    naming: Sometimes<Option<String>>,
    #[validate(required, label = "Cleanup")]
    cleanup: Sometimes<Option<String>>,
    #[serde(default)]
    nfo: bool,
    #[serde(default)]
    versions: bool,
    #[serde(default)]
    refresh: bool,
}

async fn mapping(server: &MediaServerIntegration, id: i64) -> laravel::Result<EmbyLibraryMapping> {
    mappings(server.id)
        .filter(EmbyLibraryMapping::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

/// The edit form's save (`prepareMappingData()`, then the model's own checks).
pub async fn update(
    user: Authenticated<User>,
    Params((id, mapping_id)): Params<(i64, i64)>,
    Valid(input): Valid<EditForm>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    if !offered(&user, &server) {
        laravel::abort_if(true, 403)?;
    }
    let record = mapping(&server, mapping_id).await?;
    let managed = managed(&server).await?;
    let mut values = Values::new().set("enabled", input.enabled);
    let (collection_type, name, output_path, library_id, is_managed, requested_at) =
        match input.destination_mode.as_deref() {
            Some("existing") => {
                let library_id = input.target_library_id.clone();
                let libraries = managed.libraries();
                let library = library(&libraries, library_id.as_deref());
                let library_name = library.and_then(|library| text(library, "name"));
                let library_type = library.and_then(|library| text(library, "type")).unwrap_or_default();
                let Some(library_name) = library_name
                    .filter(|name| !name.trim().is_empty() && name.chars().count() <= 255)
                    .filter(|_| LIBRARY_TYPES.contains(&library_type.as_str()))
                else {
                    return fail("target_library_id", lang::get!("Choose an available Emby library."));
                };
                let collection_type = if library_type == "mixed" {
                    input.collection_type.present().cloned().flatten()
                } else {
                    Some(library_type)
                };
                let Some(collection_type) = collection_type.filter(|kind| COLLECTION_TYPES.contains(&kind.as_str()))
                else {
                    return fail(
                        "collection_type",
                        lang::get!("Choose which content type this mapping publishes."),
                    );
                };
                let compatible = compatible_paths(&managed, library_id.as_deref());
                if compatible.is_empty() {
                    return fail(
                        "output_path",
                        lang::get!(
                            "Register a compatible writable root in the Emby companion, then refresh this integration."
                        ),
                    );
                }
                let output_path = match input.output_path.clone().filter(|path| compatible.contains(path)) {
                    Some(path) => path,
                    None => {
                        let unchanged_stale_target = record.target_library_id == library_id;
                        if compatible.len() != 1 || unchanged_stale_target {
                            return fail(
                                "output_path",
                                lang::get!("Choose an available compatible library path."),
                            );
                        }
                        compatible[0].clone()
                    }
                };
                (collection_type, library_name, output_path, library_id, false, None)
            }
            Some("new") => {
                let writable = managed.writable_paths();
                let Some(output_path) = input.output_path.clone().filter(|path| writable.contains(path)) else {
                    return fail(
                        "output_path",
                        lang::get!("Choose a destination confirmed writable by the Emby companion."),
                    );
                };
                let library_id = record.target_library_id.clone().filter(|_| record.is_managed);
                let name = input.target_library_name.clone().unwrap_or_default();
                let collection_type = input.collection_type.present().cloned().flatten().unwrap_or_default();
                // Emby already took a create request for exactly this library: keep waiting on it
                let unchanged_pending = record.library_create_requested_at.is_some()
                    && library_id.is_none()
                    && name == record.target_library_name
                    && collection_type == record.collection_type
                    && output_path == record.output_path;
                let requested = record.library_create_requested_at.filter(|_| unchanged_pending);
                (collection_type, name, output_path, library_id, true, requested)
            }
            _ => return fail("destination_mode", lang::get!("Choose an Emby library destination.")),
        };

    // The model's `saving` checks
    let source_kind = input.source_kind.clone().unwrap_or_default();
    if ![
        "vod_group",
        "series_category",
        "dynamic_group",
        "custom_playlist_group",
        "all",
    ]
    .contains(&source_kind.as_str())
    {
        invalid!("source_kind" => lang::get!("The selected :attribute is invalid.", attribute = "source kind"));
    }
    if !COLLECTION_TYPES.contains(&collection_type.as_str()) {
        invalid!("collection_type" => lang::get!("The selected :attribute is invalid.", attribute = "collection type"));
    }
    if name.trim().is_empty() {
        invalid!("target_library_name" => lang::get!("The :attribute field is required.", attribute = lang::get!("Library name")));
    }
    let identifier = if source_kind == "all" {
        "*".to_owned()
    } else {
        input.source_identifier.first().cloned().unwrap_or_default()
    };
    if identifier.is_empty() {
        invalid!("source_identifier" => lang::get!("The :attribute field is required.", attribute = lang::get!("Source")));
    }
    // A group's, category's or Dynamic Group's label is its name (`afterStateUpdated()`)
    let label = match source_kind.as_str() {
        "all" => lang::get!("All eligible items"),
        "custom_playlist_group" => input.source_label.clone().unwrap_or_default(),
        kind => named_sources(server.user_id, kind, None, None, identifier.parse().ok(), Some(1))
            .await?
            .into_iter()
            .next()
            .and_then(|row| row.name)
            .unwrap_or_default(),
    };
    if label.is_empty() {
        invalid!("source_label" => lang::get!("The :attribute field is required.", attribute = lang::get!("Mapped group")));
    }
    let naming = input
        .naming
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "media-year".to_owned());
    let cleanup = input
        .cleanup
        .present()
        .cloned()
        .flatten()
        .unwrap_or_else(|| "replace".to_owned());
    if naming.chars().count() > 64 || !["replace", "keep", "disabled"].contains(&cleanup.as_str()) {
        invalid!("cleanup" => lang::get!("The selected :attribute is invalid.", attribute = "cleanup"));
    }

    values = values
        .set("target_library_id", library_id)
        .set("target_library_name", name)
        .set("collection_type", collection_type)
        .set("output_path", output_path)
        .set("is_managed", is_managed)
        .set("library_create_requested_at", requested_at)
        .set("source_kind", source_kind)
        .set("source_identifier", identifier)
        .set("source_label", label)
        .set(
            "options",
            json_column(&json!({
                "naming": naming,
                "nfo": input.nfo,
                "versions": input.versions,
                "cleanup": cleanup,
                "refresh": input.refresh,
            })),
        )
        .set("updated_at", fresh_timestamp().await?);
    mappings(server.id)
        .filter(EmbyLibraryMapping::id.eq(record.id))
        .update_values(values)
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

/// The Enabled switch.
pub async fn flags(
    user: Authenticated<User>,
    Params((id, mapping_id)): Params<(i64, i64)>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    let record = mapping(&server, mapping_id).await?;
    if let Some(enabled) = input.enabled.filter(|enabled| *enabled != record.enabled) {
        mappings(server.id)
            .filter(EmbyLibraryMapping::id.eq(record.id))
            .update_values(
                Values::new()
                    .set("enabled", enabled)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(Redirect::back())
}

pub async fn destroy(
    user: Authenticated<User>,
    Params((id, mapping_id)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    let record = mapping(&server, mapping_id).await?;
    mappings(server.id)
        .filter(EmbyLibraryMapping::id.eq(record.id))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    mappings(server.id)
        .filter(EmbyLibraryMapping::id.is_in(ids))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// A status change Reconcile makes (`updateQuietly()`: `updated_at` untouched).
async fn set(mapping: &EmbyLibraryMapping, values: Values) -> laravel::Result<()> {
    EmbyLibraryMapping::query()
        .filter(EmbyLibraryMapping::id.eq(mapping.id))
        .update_values(values)
        .await?;
    Ok(())
}

/// "Reconcile" (`reconcile()`): finds (or creates) the mapping's Emby library again, then plans
/// a fresh revision; a mapping whose managed library is awaiting cleanup retries the cleanup.
pub async fn reconcile(
    user: Authenticated<User>,
    Params((id, mapping_id)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let server = find(&user, id).await?;
    if !offered(&user, &server) {
        laravel::abort_if(true, 403)?;
    }
    let mapping = mapping(&server, mapping_id).await?;
    let managed = managed(&server).await?;
    if mapping.status == "cleanup_pending" {
        retry_cleanup(&server, &managed, &mapping).await?;
        return Ok(Redirect::back());
    }

    // A companion-prepared library is retried even after an earlier create request: the
    // inventory check matches one that did land instead of duplicating it
    let prepared = mapping
        .is_managed
        .then(|| emby_managed::prepared_library_path(&managed, &mapping.output_path, &mapping.collection_type))
        .flatten();
    let result = emby_managed::create_library(
        &managed,
        &mapping.target_library_name,
        &mapping.collection_type,
        &[prepared.clone().unwrap_or_else(|| mapping.output_path.clone())],
        mapping.target_library_id.as_deref(),
        mapping.library_create_requested_at.is_none() || prepared.is_some(),
    )
    .await;
    if !result.success {
        let error = redact_summary(Some(&result.message));
        set(
            &mapping,
            Values::new()
                .set("status", "failed")
                .set("status_summary", lang::get!("Reconcile failed."))
                .set("error_summary", error.clone()),
        )
        .await?;
        toast(
            "danger",
            &lang::get!("Managed library reconcile failed"),
            error.as_deref(),
        )?;
        return Ok(Redirect::back());
    }

    let target_library_id = result
        .library
        .as_ref()
        .and_then(|library| library.get("id"))
        .map(crate::support::json::to_string)
        .or_else(|| mapping.target_library_id.clone());
    if target_library_id != mapping.target_library_id {
        set(
            &mapping,
            Values::new().set("target_library_id", target_library_id.clone()),
        )
        .await?;
    }
    let now = fresh_timestamp().await?;
    if target_library_id.is_none() {
        let requested = if result.created {
            Some(now)
        } else {
            mapping.library_create_requested_at
        };
        set(
            &mapping,
            Values::new()
                .set("library_create_requested_at", requested)
                .set("last_planned_revision", None::<String>)
                .set("status", "pending")
                .set("status_summary", lang::get!("Pending"))
                .set("error_summary", None::<String>),
        )
        .await?;
        toast("warning", &lang::get!("Pending"), None)?;
        return Ok(Redirect::back());
    }

    // The library was found by id but no longer matches; Emby's config isn't changed here
    if result.drift {
        set(
            &mapping,
            Values::new()
                .set("status", "drifted")
                .set(
                    "status_summary",
                    lang::get!("Emby library configuration differs from this mapping."),
                )
                .set("error_summary", None::<String>),
        )
        .await?;
        toast(
            "warning",
            &lang::get!("Managed library configuration drifted"),
            Some(&lang::get!(
                "The existing Emby library's name, type, selected path, or ID no longer matches this mapping. Choose an available destination in the mapping or update the library in Emby."
            )),
        )?;
        return Ok(Redirect::back());
    }

    if mapping.is_managed && mapping.library_create_requested_at.is_some() {
        if let Some(prepared) = &prepared {
            let operation_id =
                emby_managed::library_operation_id(server.id, &mapping.target_library_name, &mapping.collection_type);
            let committed = emby_managed::commit_library(&managed, &operation_id, prepared).await?;
            if !committed.success {
                set(
                    &mapping,
                    Values::new()
                        .set("last_planned_revision", None::<String>)
                        .set("status", "pending")
                        .set("status_summary", lang::get!("Pending"))
                        .set("error_summary", redact_summary(Some(&committed.message))),
                )
                .await?;
                toast("warning", &lang::get!("Pending"), Some(&lang::get!(&committed.message)))?;
                return Ok(Redirect::back());
            }
        }
        set(
            &mapping,
            Values::new().set("library_create_requested_at", None::<Timestamp>),
        )
        .await?;
    }

    let mapping = self::mapping(&server, mapping.id).await?;
    let settings = GeneralSettings::load().await?;
    let revision = mapping_revision(&mapping, &settings).await?.unwrap_or_default();
    set(
        &mapping,
        Values::new()
            .set("last_planned_revision", revision.clone())
            .set("status", "planned")
            .set("status_summary", lang::get!("Revision planned for companion sync."))
            .set("error_summary", None::<String>),
    )
    .await?;
    toast(
        "success",
        &lang::get!("Managed library plan updated"),
        Some(&revision.chars().take(12).collect::<String>()),
    )?;
    Ok(Redirect::back())
}

/// `retryManagedLibraryCleanup()`: aborts the prepared library again, and on success removes
/// every mapping waiting on that cleanup.
async fn retry_cleanup(
    server: &MediaServerIntegration,
    managed: &Managed,
    mapping: &EmbyLibraryMapping,
) -> laravel::Result<()> {
    let Some(prepared) = emby_managed::prepared_library_path(managed, &mapping.output_path, &mapping.collection_type)
    else {
        toast(
            "danger",
            &lang::get!("Managed library reconcile failed"),
            mapping.error_summary.as_deref(),
        )?;
        return Ok(());
    };
    let operation_id =
        emby_managed::library_operation_id(server.id, &mapping.target_library_name, &mapping.collection_type);
    let aborted = emby_managed::abort_library(managed, &operation_id, &prepared).await?;
    if !aborted.success {
        set(
            mapping,
            Values::new()
                .set("status", "cleanup_pending")
                .set("status_summary", lang::get!("Pending")),
        )
        .await?;
        toast("warning", &lang::get!("Pending"), mapping.error_summary.as_deref())?;
        return Ok(());
    }
    let waiting = mappings(server.id)
        .filter(
            EmbyLibraryMapping::status.eq("cleanup_pending")
                & EmbyLibraryMapping::target_library_name.eq(mapping.target_library_name.as_str())
                & EmbyLibraryMapping::collection_type.eq(mapping.collection_type.as_str()),
        )
        .get()
        .await?;
    let ids: Vec<i64> = waiting
        .iter()
        .filter(|candidate| {
            emby_managed::prepared_library_path(managed, &candidate.output_path, &candidate.collection_type).as_deref()
                == Some(prepared.as_str())
        })
        .map(|candidate| candidate.id)
        .collect();
    mappings(server.id)
        .filter(EmbyLibraryMapping::id.is_in(ids))
        .delete()
        .await?;
    toast("success", &lang::get!("Managed library cleanup completed"), None)?;
    Ok(())
}

pub(in crate::http::handlers::ui::media) fn routes(route: &mut Router) {
    let base = "/media-server-integrations/{record}/emby-libraries";
    route.post(base, publish);
    route.get(&format!("{base}/sources"), sources);
    route.get(&format!("{base}/labels"), labels);
    route.get(&format!("{base}/paths"), paths);
    route.post(&format!("{base}/delete"), destroy_selected);
    route.put(&format!("{base}/{{mapping}}"), update);
    route.delete(&format!("{base}/{{mapping}}"), destroy);
    route.post(&format!("{base}/{{mapping}}/flags"), flags);
    route.post(&format!("{base}/{{mapping}}/reconcile"), reconcile);
}

/// PHP's `rawurldecode()`.
fn rawurldecode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("zz"), 16)
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
