//! Post Processing (`PostProcessResource`): the user's webhooks, local scripts and emails run
//! after a playlist or EPG event, with their assignment counts, the Enabled switch and the
//! deletes. The create and edit form, with what it's assigned to and its logs, is in `form`.

mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::model::model;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Variant, toast};
use crate::models::User;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;

/// The post processes' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/post-processes", index);
    route.post("/post-processes", form::store);
    route.delete("/post-processes", destroy_selected);
    route.get("/post-processes/create", form::create);
    route.get("/post-processes/{record}/edit", form::edit);
    route.put("/post-processes/{record}", form::update);
    route.put("/post-processes/{record}/flags", flags);
    route.delete("/post-processes/{record}", destroy);
    route.post("/post-processes/{record}/processes", form::assign);
    route.delete("/post-processes/{record}/processes", form::unassign_selected);
    route.delete("/post-processes/{record}/processes/{item}", form::unassign);
    route.delete("/post-processes/{record}/logs", form::destroy_logs);
    route.delete("/post-processes/{record}/logs/{item}", form::destroy_log);
}

/// A post process, with its timestamps.
#[model(table = "post_processes")]
pub(super) struct Process {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub user_id: i64,
    pub event: String,
    pub metadata: Value,
    pub conditions: Option<Value>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// `canUseTools()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_tools"), 403)
}

/// The user's post processes.
fn owned(user: &User) -> db::Builder<Process> {
    Process::query().filter(Process::user_id.eq(user.id))
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Process> {
    access(user)?;
    owned(user).find(id).await?.or_abort(404)
}

/// A timestamp column as the panel's `DateFormatService` writes it (the column holds the
/// editor's wall clock, which reads back as UTC).
pub(super) fn date(at: Option<Timestamp>, format: &str) -> Value {
    json!(at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), format)))
}

/// The post processes.
#[derive(Page)]
#[page("post-processes/Index")]
pub struct Index {
    table: Table,
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "event"];

/// The columns the table sorts by.
const SORTABLE: &[&str] = &["enabled", "event", "created_at", "updated_at"];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let (processes, sort, pagination) = resource::paginate(owned(&user), &query, SEARCHABLE, SORTABLE, "id").await?;
    let ids: Vec<i64> = processes.iter().map(|process| process.id).collect();
    let counts: HashMap<i64, i64> = db::table("processables")
        .select([col("post_process_id").into(), db::raw!("COUNT(*)").alias("count")] as [db::Selection; 2])
        .filter(col("post_process_id").is_in(ids))
        .group_by(["post_process_id"])
        .get::<(i64, i64)>()
        .await?
        .into_iter()
        .collect();
    let rows = processes
        .into_iter()
        .map(|process| {
            Row::new(process.id.to_string())
                .cell("name", process.name.clone())
                .cell("enabled", process.enabled)
                .cell("event", process.event.clone())
                .cell("processes_count", counts.get(&process.id).copied().unwrap_or(0))
                .cell("created_at", date(process.created_at, &date_format))
                .cell("updated_at", date(process.updated_at, &date_format))
                .actions(&["edit", "delete"])
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").toggleable(),
            Column::toggle("enabled", "Enabled", "/post-processes/{key}/flags")
                .sortable()
                .toggleable(),
            Column::text("event", "Event").sortable(),
            Column::text("processes_count", "Items").toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
            Column::text("updated_at", "Updated at").sortable().hidden(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New post process", "/post-processes/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![Action::group(
            "menu",
            "Actions",
            vec![
                Action::visit("edit", "Edit", "/post-processes/{key}/edit").icon(Icon::Pencil),
                Action::delete("delete", "Delete", "/post-processes/{key}").confirm(
                    "Delete Post Process",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            ],
        )],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/post-processes").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No post processes".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The Enabled switch.
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: bool,
}

pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    Process::query()
        .filter(Process::id.eq(process.id))
        .update_values(
            db::Values::new()
                .set("enabled", input.enabled)
                .set("updated_at", resource::list::fresh_timestamp().await?),
        )
        .await?;
    Ok(Redirect::back())
}

/// The post processes deleted, with their assignments and logs (the tables' cascades).
async fn delete(ids: Vec<i64>) -> laravel::Result<()> {
    Process::query().filter(Process::id.is_in(ids)).delete().await?;
    Ok(())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    delete(vec![process.id]).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::to("/post-processes"))
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let owned: Vec<i64> = owned(&user)
        .filter(Process::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|process| process.id)
        .collect();
    delete(owned).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
