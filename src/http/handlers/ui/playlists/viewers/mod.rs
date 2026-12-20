//! Playlist Viewers (`PlaylistViewerResource`): the viewer profiles on the user's playlists (made
//! as a playlist's username plays or opens it), with their watch record counts, Clear Watch
//! Progress, the deletes (admin viewers stay), and the watch progress relink and its preview.

mod view;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Condition, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use super::auths::PLAYLIST_KINDS;
use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, Tone, persistent_toast, toast,
};
use crate::models::{PlaylistViewer, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};

/// The viewers' routes.
pub(super) fn routes(route: &mut Router) {
    route.get("/playlist-viewers", index);
    route.delete("/playlist-viewers", destroy_selected);
    route.post("/playlist-viewers/clear-progress", clear_selected);
    route.post("/playlist-viewers/relink/preview", preview_relink);
    route.post("/playlist-viewers/relink", relink);
    route.delete("/playlist-viewers/{record}", destroy);
    route.post("/playlist-viewers/{record}/clear-progress", clear);
    view::routes(route);
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name"];

/// The viewers.
#[derive(Page)]
#[page("playlist-viewers/Index")]
pub struct Index {
    table: Table,
}

/// The user's playlists of every kind: by morph alias, their ids and names.
async fn playlists(user: &User) -> laravel::Result<Vec<(&'static str, i64, String)>> {
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        name: String,
    }
    let mut found = Vec::new();
    for (morph, _, table, _) in PLAYLIST_KINDS {
        let rows: Vec<Named> = db::table(table)
            .select(["id", "name"])
            .filter(col("user_id").eq(user.id))
            .order_by(col("id").asc())
            .get()
            .await?;
        found.extend(rows.into_iter().map(|row| (morph, row.id, row.name)));
    }
    Ok(found)
}

/// The viewers of the given playlists (`whereHasMorph('viewerable', ...)`), by the morph alias
/// or the class name older rows saved.
fn of(playlists: &[(&str, i64, String)]) -> Condition {
    let mut condition = col("id").eq(0);
    for (morph, class, _, _) in PLAYLIST_KINDS {
        let ids: Vec<i64> = playlists
            .iter()
            .filter(|(kind, _, _)| *kind == morph)
            .map(|(_, id, _)| *id)
            .collect();
        if !ids.is_empty() {
            condition |= col("viewerable_type").is_in(vec![morph, class]) & col("viewerable_id").is_in(ids);
        }
    }
    condition
}

/// The morph alias of a viewer's `viewerable_type`.
fn morph_of(kind: &str) -> Option<&'static str> {
    PLAYLIST_KINDS
        .iter()
        .find(|(morph, class, _, _)| kind == *morph || kind == *class)
        .map(|(morph, _, _, _)| *morph)
}

/// The "Playlist Type" badge: the kind's label, else the class's base name (`class_basename()`).
fn type_label(kind: &str) -> String {
    match morph_of(kind).and_then(|morph| PLAYLIST_KINDS.iter().find(|entry| entry.0 == morph)) {
        Some(entry) => entry.3.to_owned(),
        None => kind.rsplit('\\').next().unwrap_or(kind).to_owned(),
    }
}

#[derive(db::FromRow)]
struct Counted {
    playlist_viewer_id: i64,
    total: i64,
}

/// `withCount('watchProgress')`.
async fn progress_counts(ids: &[i64]) -> laravel::Result<HashMap<i64, i64>> {
    let rows: Vec<Counted> = db::table("viewer_watch_progress")
        .filter(col("playlist_viewer_id").is_in(ids.to_vec()))
        .group_by(["playlist_viewer_id"])
        .select(["playlist_viewer_id"])
        .add_select([col("id").count().alias("total")])
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.playlist_viewer_id, row.total))
        .collect())
}

/// The table's query, with its filter.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ViewerQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    viewerable_type: Option<String>,
}

/// The playlist scope both relink actions take (`watchProgressScopeSchema()`).
fn scope_field(playlists: &[(&str, i64, String)]) -> Field {
    let options = playlists.iter().map(|(morph, id, name)| {
        let label = PLAYLIST_KINDS
            .iter()
            .find(|kind| kind.0 == *morph)
            .map_or("Playlist", |kind| kind.3);
        (format!("{morph}|{id}"), format!("{name} ({})", lang::get(label)))
    });
    Field::select("playlist_scope", "Scope", options)
        .placeholder("All playlists")
        .help("Leave empty to apply to all playlists.")
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ViewerQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlists = playlists(&user).await?;
    let kinds = vec![
        Choice::new("playlist", "Playlist"),
        Choice::new("custom_playlist", "Custom Playlist"),
        Choice::new("merged_playlist", "Merged Playlist"),
        Choice::new("alias", "Playlist Alias"),
    ];
    let filters = vec![TableFilter::new(
        "viewerable_type",
        "Playlist Type",
        kinds,
        query.viewerable_type.clone(),
    )];
    let mut builder = PlaylistViewer::query().filter(of(&playlists));
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(col("viewerable_type").eq(kind));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (viewers, sort, pagination) = resource::paginate(builder, &table_query, SEARCHABLE, &["name"], "id").await?;
    let ids: Vec<i64> = viewers.iter().map(|viewer| viewer.id).collect();
    let counts = progress_counts(&ids).await?;

    let rows = viewers
        .into_iter()
        .map(|viewer| {
            let morph = morph_of(&viewer.viewerable_type);
            let playlist = morph.and_then(|morph| {
                playlists
                    .iter()
                    .find(|(kind, id, _)| *kind == morph && *id == viewer.viewerable_id)
                    .map(|(_, _, name)| name.clone())
            });
            let count = counts.get(&viewer.id).copied().unwrap_or(0);
            let mut row = Row::new(viewer.id.to_string())
                .cell("name", viewer.name.clone())
                .cell("is_admin", if viewer.is_admin { "admin" } else { "viewer" })
                .cell("viewerable_type", type_label(&viewer.viewerable_type))
                .cell("playlist", playlist)
                .cell("watch_progress_count", count)
                .cell("ulid", viewer.ulid.clone())
                .actions(&["view", "delete", "clear_watch_progress"]);
            if viewer.is_admin {
                row = row
                    .disable("delete")
                    .tooltip("delete", lang::get("Admin viewers cannot be deleted"))
                    .unselectable();
            }
            if count == 0 {
                row = row.disable("clear_watch_progress");
            }
            row
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::icon(
                "is_admin",
                "Admin",
                &[
                    ("admin", Icon::ShieldCheck, Tone::Success),
                    ("viewer", Icon::User, Tone::Gray),
                ],
            ),
            Column::badge("viewerable_type", "Playlist Type").colors(&[
                ("Playlist", Tone::Primary),
                ("Custom Playlist", Tone::Info),
                ("Merged Playlist", Tone::Warning),
                ("Playlist Alias", Tone::Gray),
            ]),
            Column::text("playlist", "Playlist"),
            Column::text("watch_progress_count", "Watch Records"),
            Column::text("ulid", "Viewer ID").hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post("preview_relink", "Preview Relink", "/playlist-viewers/relink/preview")
                .icon(Icon::Eye)
                .confirm("Preview Relink", None, "Preview")
                .field(scope_field(&playlists)),
            Action::post("relink", "Relink Watch Progress", "/playlist-viewers/relink")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Relink Watch Progress",
                    Some("Scans every viewer's Continue Watching entries. Entries that no longer resolve are relinked via that TMDB ID where possible, or removed if the content is genuinely gone."),
                    "Run now",
                )
                .field(scope_field(&playlists)),
        ],
        row_actions: vec![
            Action::visit("view", "View", "/playlist-viewers/{key}").icon(Icon::Eye).icon_only(),
            Action::delete("delete", "Delete", "/playlist-viewers/{key}").icon_only().confirm(
                "Delete Playlist Viewer",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
            Action::post(
                "clear_watch_progress",
                "Clear Watch Progress",
                "/playlist-viewers/{key}/clear-progress",
            )
            .icon(Icon::EyeOff)
            .icon_only()
            .confirm(
                "Clear Watch Progress",
                Some("Are you sure you would like to do this?"),
                "Confirm",
            ),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/playlist-viewers").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
            Action::post(
                "clear_watch_progress",
                "Clear Watch Progress",
                "/playlist-viewers/clear-progress",
            )
            .icon(Icon::EyeOff)
            .confirm(
                "Clear Watch Progress",
                Some("Are you sure you would like to do this?"),
                "Confirm",
            ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters,
        empty: "No playlist viewers".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The user's viewers the ids name (`OwnsViewers::ownViewers()`).
async fn owned(user: &User, ids: Vec<i64>) -> laravel::Result<Vec<PlaylistViewer>> {
    let playlists = playlists(user).await?;
    PlaylistViewer::query()
        .filter(of(&playlists) & PlaylistViewer::id.is_in(ids))
        .get()
        .await
}

/// A viewer of the user's.
async fn find(user: &User, id: i64) -> laravel::Result<PlaylistViewer> {
    owned(user, vec![id]).await?.into_iter().next().or_abort(404)
}

/// `ClearViewerWatchProgress`: every Continue Watching entry and live watch count of the viewers.
async fn clear_progress(viewers: &[PlaylistViewer]) -> laravel::Result<()> {
    let ids: Vec<i64> = viewers.iter().map(|viewer| viewer.id).collect();
    db::table("viewer_watch_progress")
        .filter(col("playlist_viewer_id").is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn clear(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let viewer = find(&user, id).await?;
    clear_progress(&[viewer]).await?;
    toast("success", "Watch progress cleared", None)?;
    Ok(Redirect::back())
}

pub async fn clear_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    clear_progress(&owned(&user, ids).await?).await?;
    toast("success", "Watch progress cleared", None)?;
    Ok(Redirect::back())
}

/// Delete a viewer. Admin viewers can't be.
pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let viewer = find(&user, id).await?;
    laravel::abort_if(viewer.is_admin, 403)?;
    viewer.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// Delete the selected viewers, none of them an admin viewer (the bulk action was disabled then).
pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let viewers = owned(&user, ids).await?;
    if viewers.iter().any(|viewer| viewer.is_admin) {
        toast("error", "Admin viewers cannot be deleted", None)?;
        return Ok(Redirect::back());
    }
    for viewer in viewers {
        viewer.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct RelinkScope {
    playlist_scope: Option<String>,
}

/// The viewers a relink covers, each with its playlist's owner: the picked playlist's, else
/// every one of the user's (PHP swept every user's rows when no playlist was picked).
async fn scoped_viewers(user: &User, scope: Option<&str>) -> laravel::Result<HashMap<i64, i64>> {
    let mut playlists = playlists(user).await?;
    if let Some(scope) = scope.filter(|scope| !scope.is_empty()) {
        playlists.retain(|(morph, id, _)| format!("{morph}|{id}") == scope);
        laravel::abort_if(playlists.is_empty(), 404)?;
    }
    let viewers = PlaylistViewer::query().filter(of(&playlists)).get().await?;
    Ok(viewers.into_iter().map(|viewer| (viewer.id, user.id)).collect())
}

/// "Preview Relink": what a relink would do, without changing anything.
pub async fn preview_relink(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<RelinkScope>,
) -> laravel::Result<Redirect> {
    let viewers = scoped_viewers(&user, input.playlist_scope.as_deref()).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::to_second(app_time::now(&timezone));
    let counts = crate::xtream::relink_watch_progress(&viewers, false, now, &timezone).await?;
    persistent_toast(
        "info",
        "Relink preview",
        Some(&lang::trans(
            ":checked entries checked: :backfilled would be backfilled, :relinked would be relinked, :deleted would be removed as unrecoverable.",
            &[
                ("checked", &counts.checked),
                ("backfilled", &counts.backfilled),
                ("relinked", &counts.relinked),
                ("deleted", &counts.deleted),
            ],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Relink Watch Progress" (`WatchProgressLinker::pruneOrphaned()`).
pub async fn relink(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<RelinkScope>,
) -> laravel::Result<Redirect> {
    let viewers = scoped_viewers(&user, input.playlist_scope.as_deref()).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::to_second(app_time::now(&timezone));
    let counts = crate::xtream::relink_watch_progress(&viewers, true, now, &timezone).await?;
    toast(
        "success",
        "Watch progress relinked",
        Some(&lang::trans(
            ":checked entries checked: :backfilled backfilled, :relinked relinked, :deleted removed as unrecoverable.",
            &[
                ("checked", &counts.checked),
                ("backfilled", &counts.backfilled),
                ("relinked", &counts.relinked),
                ("deleted", &counts.deleted),
            ],
        )),
    )?;
    Ok(Redirect::back())
}
