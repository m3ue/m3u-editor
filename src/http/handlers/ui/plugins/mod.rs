//! Plugins (`PluginResource`, admins only): the plugins found on disk, discovered again on
//! demand, each with its page (`show`: details, Trust, Block, Enable, its settings and actions,
//! and its runs) and a run's page with its logs (`runs`). Beside it, the Overview (`overview`),
//! installing from a zip or GitHub (`installs`) and Create Plugin (`create`).

mod create;
mod installs;
mod overview;
mod runs;
mod show;

use laravel::auth::Authenticated;
use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, Tone, Variant, toast};
use crate::models::{ExtensionPlugin, User};
use crate::plugins::manager;
use laravel::lang;

const PATH: &str = "/plugins";

pub(super) fn routes(route: &mut Router) {
    // These wait on GitHub (a download alone may take two minutes), or on a plugin's upload
    let slow = || Timeout::after(5.minutes());
    route.get(PATH, index);
    route.post(&format!("{PATH}/discover"), discover);
    route.put(&format!("{PATH}/{{record}}/enabled"), show::enabled);
    route.post(&format!("{PATH}/{{record}}/uninstall"), show::uninstall);
    route.get(&format!("{PATH}/{{record}}"), show::show);
    route.post(&format!("{PATH}/{{record}}/trust"), show::trust);
    route.post(&format!("{PATH}/{{record}}/block"), show::block);
    route.post(&format!("{PATH}/{{record}}/verify"), show::verify);
    route
        .post(&format!("{PATH}/{{record}}/install"), show::install)
        .middleware(slow());
    route
        .post(&format!("{PATH}/{{record}}/check-updates"), show::check_updates)
        .middleware(slow());
    route.put(&format!("{PATH}/{{record}}/settings"), show::save_settings);
    route.post(&format!("{PATH}/{{record}}/actions/{{action}}"), show::run_action);
    route.get(&format!("{PATH}/{{record}}/runs/{{run}}"), runs::show);
    route.post(&format!("{PATH}/{{record}}/runs/{{run}}/cancel"), runs::cancel);

    route.get(overview::PATH, overview::index);
    // Every plugin's repository, one after another
    route
        .post(&format!("{}/check-updates", overview::PATH), overview::check_updates)
        .middleware(Timeout::after(15.minutes()));

    let installs = installs::PATH;
    route.get(installs, installs::index);
    route
        .post(&format!("{installs}/upload"), installs::upload)
        .middleware(LimitUploads::megabytes(51))
        .middleware(slow());
    route
        .post(&format!("{installs}/github"), installs::github)
        .middleware(slow());
    route.get(&format!("{installs}/{{record}}"), installs::show);
    route
        .post(&format!("{installs}/{{record}}/install"), installs::install)
        .middleware(slow());
    route.post(&format!("{installs}/{{record}}/discard"), installs::discard);

    let create = create::PATH;
    route.get(create, create::create);
    route.post(create, create::store).precognitive();
    route.get(&format!("{create}/ready"), create::ready);
    route.get(&format!("{create}/download"), create::download);
}

/// `canManagePlugins()`: admins, while plugins are on.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin || !crate::config::editor().plugins_enabled(), 403)
}

async fn find(user: &User, id: i64) -> laravel::Result<ExtensionPlugin> {
    access(user)?;
    ExtensionPlugin::query()
        .filter(ExtensionPlugin::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

/// A state as the page reads it (`pending_review` as "Pending review").
fn label(state: &str) -> String {
    let words = state.replace('_', " ");
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// A state's badge color.
fn tone(state: &str) -> Tone {
    match state {
        "valid" | "trusted" | "verified" | "installed" | "completed" => Tone::Success,
        "pending_review" | "unknown" | "pending" | "running" | "uninstalled" | "stale" => Tone::Warning,
        "cancelled" => Tone::Gray,
        _ => Tone::Danger,
    }
}

/// The badge colors of the states, by their labels.
const STATE_COLORS: &[(&str, Tone)] = &[
    ("Valid", Tone::Success),
    ("Trusted", Tone::Success),
    ("Verified", Tone::Success),
    ("Installed", Tone::Success),
    ("Completed", Tone::Success),
    ("Pending review", Tone::Warning),
    ("Unknown", Tone::Warning),
    ("Pending", Tone::Warning),
    ("Running", Tone::Warning),
    ("Uninstalled", Tone::Warning),
    ("Stale", Tone::Warning),
    ("Cancelled", Tone::Gray),
    ("*", Tone::Danger),
];

/// Only an installed, available, valid, trusted and verified plugin can be switched on.
fn ready(plugin: &ExtensionPlugin) -> bool {
    plugin.is_installed()
        && plugin.available
        && plugin.validation_status == "valid"
        && plugin.is_trusted()
        && plugin.integrity_status == "verified"
}

#[derive(Page)]
#[page("plugins/Index")]
pub struct Index {
    actions: Vec<Action>,
    table: Table,
}

const SEARCHABLE: &[&str] = &["name", "plugin_id", "description"];
const SORTABLE: &[&str] = &["name", "plugin_id", "enabled", "updated_at"];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    manager::recover_stale_runs_by_config().await?;
    let query = TableQuery {
        sort: query.sort.clone().or_else(|| Some("name".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Asc)),
        ..query
    };
    let (plugins, sort, pagination) = resource::paginate(
        // Plugins built for another plugin API can't run here, so they aren't listed
        ExtensionPlugin::query().filter(ExtensionPlugin::installation_status.ne("incompatible")),
        &query,
        SEARCHABLE,
        SORTABLE,
        "id",
    )
    .await?;
    let rows = plugins
        .into_iter()
        .map(|plugin| {
            let mut row = Row::new(plugin.id.to_string())
                .cell("name", plugin.name.clone())
                .description("name", plugin.plugin_id.clone())
                .cell("version", plugin.version.clone())
                .placeholder("version", "-")
                .cell("validation_status", label(&plugin.validation_status))
                .cell("trust_state", label(&plugin.trust_state))
                .cell("integrity_status", label(&plugin.integrity_status))
                .cell("installation_status", label(&plugin.installation_status))
                .cell("enabled", plugin.enabled)
                .actions(if show::installable(&plugin) {
                    &["install", "view"]
                } else {
                    &["view"]
                });
            if !plugin.enabled && !ready(&plugin) {
                row = row
                    .disable("enabled")
                    .tooltip("enabled", lang::get!("Trust the plugin before enabling it."));
            }
            row
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("version", "Version"),
            Column::badge("validation_status", "Validation").colors(STATE_COLORS),
            Column::badge("trust_state", "Trust").colors(STATE_COLORS),
            Column::badge("integrity_status", "Integrity").colors(STATE_COLORS),
            Column::badge("installation_status", "Installation")
                .colors(STATE_COLORS)
                .toggleable(),
            Column::toggle("enabled", "Enabled", format!("{PATH}/{{key}}/enabled")).sortable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::post("install", "Install", format!("{PATH}/{{key}}/install"))
                .icon(Icon::Download)
                .icon_only(),
            Action::visit("view", "View", format!("{PATH}/{{key}}"))
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: Vec::new(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No plugins found"),
    };
    Ok(Index {
        actions: vec![
            Action::visit("add", "Install Plugin", installs::PATH)
                .icon(Icon::Download)
                .variant(Variant::Default),
            Action::post("discover", "Discover plugins", format!("{PATH}/discover")).icon(Icon::RefreshCw),
        ],
        table,
    }
    .render())
}

/// `discover()`: reads the plugin directories again.
pub async fn discover(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let found = manager::discover().await?;
    toast(
        "success",
        &lang::get!("Found :count plugin(s)", count = found.len()),
        None,
    )?;
    Ok(Redirect::back())
}
