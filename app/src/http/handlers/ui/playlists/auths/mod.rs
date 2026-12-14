//! Playlist Auths (`PlaylistAuthResource`): the user's logins for their playlists' outputs and
//! Xtream API, each assigned to at most one playlist, with their DVR recordings and storage.
//! The create and edit form is in `form`.

mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::{PlaylistAuth, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, numbers, php_date_format};

/// The auths' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/playlist-auths", index);
    route.post("/playlist-auths", form::store);
    route.delete("/playlist-auths", destroy_selected);
    route.get("/playlist-auths/create", form::create);
    route.get("/playlist-auths/{record}/edit", form::edit);
    route.put("/playlist-auths/{record}", form::update);
    route.delete("/playlist-auths/{record}", destroy);
    route.put("/playlist-auths/{record}/flags", flags);
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "username"];

/// The columns the table sorts by.
const SORTABLE: &[&str] = &["id", "name", "username", "enabled", "created_at", "updated_at"];

/// The playlist kinds an auth may be assigned to: the morph alias (and the class name older
/// assignments saved), the table and the label `assigned_playlist` gives it.
pub(super) const PLAYLIST_KINDS: [(&str, &str, &str, &str); 4] = [
    ("playlist", "App\\Models\\Playlist", "playlists", "Playlist"),
    (
        "custom_playlist",
        "App\\Models\\CustomPlaylist",
        "custom_playlists",
        "Custom Playlist",
    ),
    (
        "merged_playlist",
        "App\\Models\\MergedPlaylist",
        "merged_playlists",
        "Merged Playlist",
    ),
    (
        "alias",
        "App\\Models\\PlaylistAlias",
        "playlist_aliases",
        "Playlist Alias",
    ),
];

/// The auths.
#[derive(Page)]
#[page("playlist-auths/Index")]
pub struct Index {
    table: Table,
}

/// The user's auths (`getTableQuery()`).
fn owned(user: &User) -> db::Builder<PlaylistAuth> {
    PlaylistAuth::query().filter(PlaylistAuth::user_id.eq(user.id))
}

/// An auth of the user's.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<PlaylistAuth> {
    owned(user).find(id).await?.or_abort(404)
}

/// The editor's wall clock, as the `timestamp(0)` columns hold it (read back as UTC).
pub(super) async fn now() -> laravel::Result<Timestamp> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::to_second(app_time::now(&timezone)))
}

#[derive(db::FromRow)]
struct Assignment {
    playlist_auth_id: i64,
    authenticatable_type: String,
    authenticatable_id: i64,
}

/// The playlist an auth is assigned to (`getAssignedModel()`): its morph alias, id and name.
pub(super) async fn assignments(ids: &[i64]) -> laravel::Result<HashMap<i64, (&'static str, i64, String)>> {
    let rows: Vec<Assignment> = db::table("authenticatables")
        .select(["playlist_auth_id", "authenticatable_type", "authenticatable_id"])
        .filter(col("playlist_auth_id").is_in(ids.to_vec()))
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut found = HashMap::new();
    for row in rows {
        // `hasOne()`: the first assignment
        if found.contains_key(&row.playlist_auth_id) {
            continue;
        }
        let Some((morph, _, table, _)) = PLAYLIST_KINDS
            .iter()
            .find(|(morph, class, _, _)| row.authenticatable_type == *morph || row.authenticatable_type == *class)
        else {
            continue;
        };
        let name: Option<String> = db::table(*table)
            .filter(col("id").eq(row.authenticatable_id))
            .value("name")
            .await?;
        if let Some(name) = name {
            found.insert(row.playlist_auth_id, (*morph, row.authenticatable_id, name));
        }
    }
    Ok(found)
}

#[derive(db::FromRow)]
struct Recordings {
    playlist_auth_id: i64,
    total: i64,
}

/// `DvrRecordingResource::formatFileSize()`.
fn file_size(bytes: i64) -> String {
    let bytes = bytes as f64;
    if bytes >= 1024.0 * 1024.0 * 1024.0 {
        format!("{} GB", numbers::number_format(bytes / 1024.0 / 1024.0 / 1024.0, 1))
    } else {
        format!("{} MB", numbers::number_format(bytes / 1024.0 / 1024.0, 1))
    }
}

/// The "DVR Storage" cell: used of the quota, "N/A" without DVR.
async fn storage(auth: &PlaylistAuth) -> laravel::Result<String> {
    if !auth.dvr_enabled.unwrap_or(false) {
        return Ok("N/A".to_owned());
    }
    let used = crate::xtream::used_bytes(col("r.playlist_auth_id").eq(auth.id)).await?;
    let used = if used > 0 { file_size(used) } else { "N/A".to_owned() };
    Ok(match auth.dvr_storage_quota_gb {
        None => format!("{used} / ∞"),
        Some(quota) => format!("{used} / {quota} GB"),
    })
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };

    let (auths, sort, pagination) = resource::paginate(owned(&user), &query, SEARCHABLE, SORTABLE, "id").await?;
    let ids: Vec<i64> = auths.iter().map(|auth| auth.id).collect();
    let assigned = assignments(&ids).await?;
    let recordings: HashMap<i64, i64> = db::table("dvr_recordings")
        .filter(col("playlist_auth_id").is_in(ids.clone()))
        .group_by(["playlist_auth_id"])
        .select(["playlist_auth_id"])
        .add_select([col("id").count().alias("total")])
        .get::<Recordings>()
        .await?
        .into_iter()
        .map(|row| (row.playlist_auth_id, row.total))
        .collect();

    let mut rows = Vec::with_capacity(auths.len());
    for auth in &auths {
        rows.push(
            Row::new(auth.id.to_string())
                .cell("id", auth.id)
                .cell("name", auth.name.clone())
                .cell("username", auth.username.clone())
                .cell(
                    "assigned_model_name",
                    assigned
                        .get(&auth.id)
                        .map(|(_, _, name)| name.clone())
                        .unwrap_or_default(),
                )
                .cell("dvr_recordings_count", recordings.get(&auth.id).copied().unwrap_or(0))
                .cell("storage_used_bytes", storage(auth).await?)
                .cell("enabled", auth.enabled.unwrap_or(true))
                .cell("created_at", json!(formatted(auth.created_at)))
                .cell("updated_at", json!(formatted(auth.updated_at)))
                .actions(&["edit", "delete"]),
        );
    }

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("id", "ID").sortable().toggleable(),
            Column::text("name", "Name").sortable(),
            Column::text("username", "Username").sortable().toggleable(),
            Column::text("assigned_model_name", "Assigned To").toggleable(),
            Column::badge("dvr_recordings_count", "Recordings").toggleable(),
            Column::text("storage_used_bytes", "DVR Storage").toggleable(),
            Column::toggle("enabled", "Enabled", "/playlist-auths/{key}/flags")
                .sortable()
                .toggleable()
                .tooltip("Toggle auth status"),
            Column::text("created_at", "Created at").sortable().hidden(),
            Column::text("updated_at", "Updated at").sortable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New playlist auth", "/playlist-auths/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::visit("edit", "Edit", "/playlist-auths/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            Action::delete("delete", "Delete", "/playlist-auths/{key}")
                .icon_only()
                .confirm(
                    "Delete Playlist Auth",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/playlist-auths").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: Some("edit".to_owned()),
        poll: None,
        filters: Vec::new(),
        empty: "No playlist auths".to_owned(),
    };
    Ok(Index { table }.render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

/// The Enabled switch.
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let auth = find(&user, id).await?;
    if let Some(enabled) = input.enabled {
        PlaylistAuth::query()
            .filter(PlaylistAuth::id.eq(auth.id))
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now().await?))
            .await?;
    }
    Ok(Redirect::back())
}

/// Delete an auth. Its assignment, notifications and push tokens go with it (their foreign
/// keys cascade, as PHP's `deleting` hook did by hand).
pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    find(&user, id).await?.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::to("/playlist-auths"))
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for auth in owned(&user).filter(PlaylistAuth::id.is_in(ids)).get().await? {
        auth.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
