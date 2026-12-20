//! A plugin run's page (`ViewPluginRun`): its details, payload and result, Cancel while it's
//! pending or running, and its log lines (`LogsRelationManager`).

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::Value;

use super::{PATH, find, label, tone};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Crumb, Detail, Icon, Row, Table, TableQuery, Tone, toast,
};
use crate::models::{ExtensionPlugin, ExtensionPluginRun, ExtensionPluginRunLog, User};
use crate::plugins::manager;
use crate::support::lang;

#[derive(Page)]
#[page("plugins/Run")]
pub struct Run {
    title: String,
    breadcrumbs: Vec<Crumb>,
    back: String,
    actions: Vec<Action>,
    details: Vec<Detail>,
    /// The run's payload and result, as JSON.
    payload: Option<String>,
    result: Option<String>,
    /// Whether the run may still change (the page reloads while it does).
    active: bool,
    table: Table,
}

async fn find_run(plugin: &ExtensionPlugin, id: i64) -> laravel::Result<ExtensionPluginRun> {
    ExtensionPluginRun::query()
        .filter(ExtensionPluginRun::id.eq(id))
        .filter(ExtensionPluginRun::extension_plugin_id.eq(plugin.id))
        .first()
        .await?
        .or_abort(404)
}

fn timestamp(at: Option<laravel::time::Timestamp>) -> String {
    at.map_or_else(|| "-".to_owned(), |at| at.strftime("%b %-d, %Y %H:%M:%S").to_string())
}

fn pretty(value: Option<&Value>) -> Option<String> {
    value
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::to_string_pretty(value).ok())
}

const LOG_COLORS: &[(&str, Tone)] = &[
    ("debug", Tone::Gray),
    ("info", Tone::Info),
    ("warning", Tone::Warning),
    ("error", Tone::Danger),
];

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params((id, run_id)): Params<(i64, i64)>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let plugin = find(&user, id).await?;
    manager::recover_stale_runs_by_config().await?;
    let run = find_run(&plugin, run_id).await?;
    let active = matches!(run.status.as_str(), "pending" | "running");
    let query = TableQuery {
        sort: Some("id".to_owned()),
        direction: query.direction.or(Some(resource::Direction::Asc)),
        ..query
    };
    let (logs, sort, pagination) = resource::paginate(
        ExtensionPluginRunLog::query().filter(ExtensionPluginRunLog::extension_plugin_run_id.eq(run.id)),
        &query,
        &["message"],
        &["id"],
        "id",
    )
    .await?;
    let rows = logs
        .into_iter()
        .map(|log| {
            Row::new(log.id.to_string())
                .cell("created_at", timestamp(log.created_at))
                .cell("level", log.level)
                .cell("message", log.message)
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("created_at", "Time"),
            Column::badge("level", "Level").colors(LOG_COLORS),
            Column::text("message", "Message"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: Vec::new(),
        bulk_actions: Vec::new(),
        record_action: None,
        poll: active.then_some(3),
        select_all: None,
        filters: Vec::new(),
        empty: lang::get("No log lines"),
    };
    let mut actions = Vec::new();
    if active && !run.cancel_requested {
        actions.push(
            Action::post(
                "cancel",
                "Cancel run",
                format!("{PATH}/{}/runs/{}/cancel", plugin.id, run.id),
            )
            .icon(Icon::CircleStop)
            .confirm("Cancel run", Some("The run stops at its next heartbeat."), "Cancel run"),
        );
    }
    let name = run.action.clone().or_else(|| run.hook.clone()).unwrap_or_default();
    let mut details = vec![
        Detail::text("Plugin", plugin.name.clone()),
        Detail::text(
            if run.invocation_type == "hook" {
                "Hook"
            } else {
                "Action"
            },
            name.clone(),
        ),
        Detail::badge("Status", label(&run.status), tone(&run.status)),
        Detail::text("Trigger", label(&run.trigger)),
        Detail::boolean("Dry Run", run.dry_run),
        Detail::text("Progress", format!("{}%", run.progress)),
        Detail::text("Started", timestamp(run.started_at.or(run.created_at))),
        Detail::text("Finished", timestamp(run.finished_at)),
    ];
    if let Some(message) = run.progress_message.clone().filter(|message| !message.is_empty()) {
        details.push(Detail::text("Progress Message", message));
    }
    if let Some(summary) = run.summary.clone().filter(|summary| !summary.is_empty()) {
        details.push(Detail::text("Summary", summary));
    }
    if run.cancel_requested && active {
        details.push(Detail::badge("Cancellation", lang::get("Requested"), Tone::Warning));
    }
    Ok(Run {
        title: name.to_string(),
        // Its plugin's Runs tab, where the run was opened from.
        breadcrumbs: vec![Crumb::new(
            plugin.name.clone(),
            format!("{PATH}/{}?view=runs", plugin.id),
        )],
        back: format!("{PATH}/{}?view=runs", plugin.id),
        actions,
        details,
        payload: pretty(run.payload.as_ref()),
        result: pretty(run.result.as_ref()),
        active,
        table,
    }
    .render())
}

pub async fn cancel(
    Authenticated(user): Authenticated<User>,
    Params((id, run_id)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    let run = find_run(&plugin, run_id).await?;
    if matches!(run.status.as_str(), "pending" | "running") {
        manager::request_cancellation(&run).await?;
        toast("success", "Cancellation requested", None)?;
    }
    Ok(Redirect::back())
}
