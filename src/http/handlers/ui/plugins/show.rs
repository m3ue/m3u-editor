//! A plugin's page (`EditPlugin`): its details, Enable / Disable, Trust, Block and Check for File
//! Changes, its manifest's actions (each a form that queues a run), its settings form, and its
//! runs (`RunsRelationManager`).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{PATH, STATE_COLORS, find, installs as install_pages, label, ready, tone};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableQuery, Tone,
    Variant, toast,
};
use crate::models::{ExtensionPlugin, ExtensionPluginRun, User};
use crate::plugins::{installs, manager, manifest, official};
use laravel::lang;

#[derive(Page)]
#[page("plugins/Show")]
pub struct Show {
    title: String,
    description: Option<String>,
    actions: Vec<Action>,
    overview: PluginOverview,
    /// The settings form, when the plugin has settings.
    settings: Option<Form>,
    table: Table,
}

/// A manifest field's text, or `fallback`.
fn text<'a>(field: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    field.get(key).and_then(Value::as_str).unwrap_or(fallback)
}

/// A manifest value as a select option's value.
fn option_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `PluginSchemaMapper`: a manifest field as the kit's field.
async fn field(definition: &Value, user_id: i64) -> laravel::Result<Field> {
    let id = text(definition, "id", "");
    let name = text(definition, "label", id);
    let multiple = definition.get("multiple").and_then(Value::as_bool).unwrap_or(false);
    let options = |pairs: Vec<(String, String)>| -> Field {
        if multiple {
            Field::multi_select(
                id,
                name,
                pairs.iter().map(|(value, label)| Choice::new(value, label)).collect(),
            )
        } else {
            Field::select(id, name, pairs)
        }
    };
    let mut field = match text(definition, "type", "text") {
        "boolean" => Field::toggle(id, name),
        "number" => Field::number(
            id,
            name,
            definition.get("min").and_then(Value::as_i64),
            definition.get("max").and_then(Value::as_i64),
        ),
        "textarea" => Field::textarea(id, name),
        "tags" => Field::tags(id, name, &[]),
        "cron" => Field::cron(id, name),
        "select" => options(
            definition
                .get("options")
                .and_then(Value::as_object)
                .map(|options| {
                    options
                        .iter()
                        .map(|(value, label)| (value.clone(), option_value(label)))
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "model_select" => options(manager::model_options(definition, user_id).await?),
        _ => Field::text(id, name),
    };
    if let Some(help) = definition.get("helper_text").and_then(Value::as_str) {
        field = field.help(help);
    }
    if definition.get("required").and_then(Value::as_bool).unwrap_or(false) {
        field = field.required();
    }
    Ok(field)
}

/// A manifest's field list as form sections: its `section`s each a section, the fields around
/// them in untitled ones.
async fn sections(fields: &[Value], user_id: i64) -> laravel::Result<Vec<FormSection>> {
    let mut sections = Vec::new();
    let mut loose = Vec::new();
    for definition in fields {
        if text(definition, "type", "") == "section" {
            if !loose.is_empty() {
                sections.push(FormSection::new(None, std::mem::take(&mut loose)));
            }
            let mut inner = Vec::new();
            for child in definition.get("fields").and_then(Value::as_array).into_iter().flatten() {
                inner.push(field(child, user_id).await?);
            }
            let mut section = FormSection::new(Some(text(definition, "label", "")), inner);
            if let Some(description) = definition.get("description").and_then(Value::as_str) {
                section = section.description(description);
            }
            sections.push(section);
        } else {
            loose.push(field(definition, user_id).await?);
        }
    }
    if !loose.is_empty() {
        sections.push(FormSection::new(None, loose));
    }
    Ok(sections)
}

/// A field's starting value: the saved setting, else the manifest's default.
fn values(fields: &[Value], saved: &Value) -> BTreeMap<String, Value> {
    manager::flatten_fields(fields)
        .into_iter()
        .filter_map(|definition| {
            let id = definition.get("id")?.as_str()?.to_owned();
            let value = saved.get(&id).cloned().or_else(|| definition.get("default").cloned())?;
            // A select's value is its option's key
            let value = match (text(&definition, "type", ""), value) {
                ("select" | "model_select", Value::Array(items)) => {
                    Value::Array(items.iter().map(|item| Value::String(option_value(item))).collect())
                }
                ("select" | "model_select", Value::Null) => Value::Null,
                ("select" | "model_select", other) => Value::String(option_value(&other)),
                (_, other) => other,
            };
            Some((id, value))
        })
        .collect()
}

/// An official plugin whose files the editor doesn't have yet.
pub(super) fn installable(plugin: &ExtensionPlugin) -> bool {
    official::official(&plugin.plugin_id).is_some() && plugin.source_type == "official" && plugin.path.is_none()
}

/// Whether the plugin's newest release is one the editor can look for and install.
fn has_releases(plugin: &ExtensionPlugin) -> bool {
    installs::is_managed(&plugin.source_type)
        && (official::official(&plugin.plugin_id).is_some() || plugin.repository.is_some())
}

/// An installed plugin with a newer release to install.
fn updatable(plugin: &ExtensionPlugin) -> bool {
    has_releases(plugin) && plugin.path.is_some() && plugin.has_update_available()
}

/// The page's header actions: install or update, the manifest's actions while it can run,
/// then the switches.
async fn header_actions(plugin: &ExtensionPlugin, user_id: i64) -> laravel::Result<Vec<Action>> {
    let base = format!("{PATH}/{}", plugin.id);
    let mut actions = Vec::new();
    if installable(plugin) {
        actions.push(
            Action::post("install", "Install", format!("{base}/install"))
                .icon(Icon::Download)
                .variant(Variant::Default),
        );
    } else if updatable(plugin) {
        let version = plugin.latest_version.clone().unwrap_or_default();
        actions.push(
            Action::post(
                "install",
                &lang::get!("Update to :version", version = version),
                format!("{base}/install"),
            )
            .icon(Icon::Download)
            .variant(Variant::Default),
        );
    }
    if plugin.can_run() {
        for definition in plugin.action_definitions() {
            let id = text(&definition, "id", "");
            if id.is_empty() {
                continue;
            }
            let mut action =
                Action::post(id, text(&definition, "label", id), format!("{base}/actions/{id}")).icon(Icon::Play);
            let fields = definition
                .get("fields")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for section in sections(&fields, user_id).await? {
                for field in section.fields {
                    action = action.field(field);
                }
            }
            if definition
                .get("requires_confirmation")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let description = definition.get("description").and_then(Value::as_str);
                action = action.confirm(text(&definition, "label", id), description, "Run");
            }
            actions.push(action);
        }
    }
    if plugin.enabled {
        actions.push(
            Action::put("disable", "Disable", format!("{base}/enabled"))
                .icon(Icon::CircleStop)
                .field(Field::hidden("enabled", Value::Bool(false))),
        );
    } else if ready(plugin) {
        actions.push(
            Action::put("enable", "Enable", format!("{base}/enabled"))
                .icon(Icon::Play)
                .variant(Variant::Default)
                .field(Field::hidden("enabled", Value::Bool(true))),
        );
    }
    let permissions = plugin
        .permission_names()
        .iter()
        .map(|permission| format!("- {}", permission_description(permission)))
        .collect::<Vec<_>>()
        .join("\n");
    let mut security =
        vec![Action::post("verify", "Check for File Changes", format!("{base}/verify")).icon(Icon::Fingerprint)];
    if has_releases(plugin) {
        security.push(
            Action::post("check-updates", "Check for updates", format!("{base}/check-updates")).icon(Icon::RefreshCw),
        );
    }
    if !plugin.is_trusted() || plugin.integrity_status != "verified" {
        let description = lang::get!(
            "Trusting runs this plugin's code with these permissions:\n:permissions",
            permissions = permissions
        );
        security.push(
            Action::post("trust", "Trust", format!("{base}/trust"))
                .icon(Icon::ShieldCheck)
                .confirm("Trust plugin", Some(&description), "Trust"),
        );
    }
    if plugin.trust_state != "blocked" {
        security.push(
            Action::post("block", "Block", format!("{base}/block"))
                .icon(Icon::Ban)
                .confirm(
                    "Block plugin",
                    Some("The plugin is disabled and can't run until it's trusted again."),
                    "Block",
                ),
        );
    }
    if installs::can_uninstall(plugin) && !installable(plugin) {
        security.push(
            Action::post("uninstall", "Uninstall", format!("{base}/uninstall"))
                .icon(Icon::Trash2)
                .variant(Variant::Destructive)
                .confirm(
                    "Uninstall plugin",
                    Some("Deletes the plugin's files. Channels and guides it added stay where they are."),
                    "Uninstall",
                )
                .field(Field::toggle("purge", "Delete its data too").help(
                    "Its settings, run history, saved state and files. Leave off to keep them for a later install.",
                )),
        );
    }
    actions.push(Action::group("security", "Security", security).icon(Icon::ShieldAlert));
    Ok(actions)
}

/// A permission with what it allows.
fn permission_description(permission: &str) -> String {
    manifest::PERMISSIONS
        .iter()
        .find(|(name, _)| *name == permission)
        .map_or_else(
            || permission.to_owned(),
            |(name, description)| format!("{name}: {}", lang::get!(description)),
        )
}

/// One of the four checks a plugin passes before it runs.
#[typescript]
#[derive(Serialize)]
pub struct PluginCheck {
    /// `validation`, `trust`, `integrity` or `installation`.
    key: &'static str,
    label: String,
    value: String,
    tone: Tone,
}

/// A manifest entry the page lists: a permission, hook, action or API endpoint.
#[typescript]
#[derive(Serialize)]
pub struct PluginEntry {
    name: String,
    /// The entry's label, when the manifest gives one apart from its name.
    label: Option<String>,
    description: Option<String>,
}

/// What the plugin page shows about the plugin (`EditPlugin`'s infolist).
#[typescript]
#[derive(Serialize)]
pub struct PluginOverview {
    plugin_id: String,
    version: Option<String>,
    api_version: Option<String>,
    enabled: bool,
    available: bool,
    checks: Vec<PluginCheck>,
    validation_errors: Vec<String>,
    permissions: Vec<PluginEntry>,
    capabilities: Vec<String>,
    hooks: Vec<PluginEntry>,
    actions: Vec<PluginEntry>,
    endpoints: Vec<PluginEntry>,
    source: String,
    path: Option<String>,
    repository: Option<String>,
    trust_reason: Option<String>,
    trusted_at: Option<String>,
    validated_at: Option<String>,
    verified_at: Option<String>,
}

/// A manifest list of objects (actions, API endpoints) as entries.
pub(super) fn entries(definitions: Vec<Value>) -> Vec<PluginEntry> {
    definitions
        .iter()
        .map(|definition| {
            let id = text(definition, "id", "").to_owned();
            PluginEntry {
                label: definition
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|label| *label != id)
                    .map(str::to_owned),
                description: definition.get("description").and_then(Value::as_str).map(str::to_owned),
                name: id,
            }
        })
        .collect()
}

/// A described name from one of the manifest's lists (`PERMISSIONS`, `HOOKS`).
pub(super) fn described(name: String, known: &[(&str, &str)]) -> PluginEntry {
    let description = known
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, description)| lang::get!(description));
    PluginEntry {
        name,
        label: None,
        description,
    }
}

fn overview(plugin: &ExtensionPlugin) -> PluginOverview {
    let check = |key, name: &str, state: &str| PluginCheck {
        key,
        label: lang::get!(name),
        value: label(state),
        tone: tone(state),
    };
    let when = |at: Option<Timestamp>| at.map(|at| at.strftime("%b %-d, %Y %H:%M").to_string());
    PluginOverview {
        plugin_id: plugin.plugin_id.clone(),
        version: plugin.version.clone(),
        api_version: plugin.api_version.clone(),
        enabled: plugin.enabled,
        available: plugin.available,
        checks: vec![
            check("validation", "Validation", &plugin.validation_status),
            check("trust", "Trust", &plugin.trust_state),
            check("integrity", "Integrity", &plugin.integrity_status),
            check("installation", "Installation", &plugin.installation_status),
        ],
        validation_errors: plugin
            .validation_errors
            .as_ref()
            .and_then(Value::as_array)
            .map(|errors| errors.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default(),
        permissions: plugin
            .permission_names()
            .into_iter()
            .map(|name| described(name, manifest::PERMISSIONS))
            .collect(),
        capabilities: plugin.capability_names(),
        hooks: plugin
            .hook_names()
            .into_iter()
            .map(|name| described(name, manifest::HOOKS))
            .collect(),
        actions: entries(plugin.action_definitions()),
        endpoints: entries(
            plugin
                .api_endpoints
                .as_ref()
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        ),
        source: label(&plugin.source_type),
        path: plugin.path.clone(),
        repository: plugin.repository.clone().filter(|repository| !repository.is_empty()),
        trust_reason: plugin.trust_reason.clone().filter(|reason| !reason.is_empty()),
        trusted_at: when(plugin.trusted_at),
        validated_at: when(plugin.last_validated_at),
        verified_at: when(plugin.integrity_verified_at),
    }
}

const RUN_SORTABLE: &[&str] = &["created_at", "status"];

/// The runs table, newest first.
async fn runs(plugin: &ExtensionPlugin, query: TableQuery) -> laravel::Result<Table> {
    let query = TableQuery {
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        ..query
    };
    let (runs, sort, pagination) = resource::paginate(
        ExtensionPluginRun::query().filter(ExtensionPluginRun::extension_plugin_id.eq(plugin.id)),
        &query,
        &[],
        RUN_SORTABLE,
        "id",
    )
    .await?;
    let active = runs
        .iter()
        .any(|run| matches!(run.status.as_str(), "pending" | "running"));
    let rows = runs
        .into_iter()
        .map(|run| {
            Row::new(run.id.to_string())
                .cell(
                    "name",
                    run.action.clone().or_else(|| run.hook.clone()).unwrap_or_default(),
                )
                .description("name", label(&run.invocation_type))
                .cell("trigger", label(&run.trigger))
                .cell("status", label(&run.status))
                .cell("dry_run", run.dry_run)
                .cell("progress", run.progress)
                .cell("summary", run.summary.clone())
                .placeholder("summary", "-")
                .cell(
                    "created_at",
                    run.created_at.map(|at| at.strftime("%b %-d, %Y %H:%M:%S").to_string()),
                )
                .actions(&["view"])
        })
        .collect();
    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Run"),
            Column::badge("trigger", "Trigger"),
            Column::badge("status", "Status").colors(STATE_COLORS).sortable(),
            Column::boolean("dry_run", "Dry Run").toggleable(),
            Column::progress("progress", "Progress"),
            Column::text("summary", "Summary"),
            Column::text("created_at", "Started").sortable(),
        ],
        rows,
        search: None,
        searchable: false,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::visit("view", "View", format!("{PATH}/{}/runs/{{key}}", plugin.id))
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: Vec::new(),
        record_action: None,
        poll: active.then_some(3),
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No runs yet"),
    })
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let plugin = find(&user, id).await?;
    manager::recover_stale_runs_by_config().await?;
    let fields = plugin.settings_fields();
    let settings = if fields.is_empty() {
        None
    } else {
        Some(Form {
            url: format!("{PATH}/{}/settings", plugin.id),
            method: Method::Put,
            tabs: vec![FormTab::new("settings", "Settings", sections(&fields, user.id).await?)],
            values: values(&fields, &manager::settings_for(&plugin)),
            submit_label: lang::get!("Save settings"),
        })
    };
    Ok(Show {
        title: plugin.name.clone(),
        description: plugin.description.clone(),
        actions: header_actions(&plugin, user.id).await?,
        overview: overview(&plugin),
        settings,
        table: runs(&plugin, query).await?,
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Enabled {
    enabled: bool,
}

/// The list's switch and the page's Enable / Disable.
pub async fn enabled(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Enabled>,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    match manager::set_enabled(&plugin, input.enabled).await {
        Ok(_) if input.enabled => toast("success", "Plugin enabled", None)?,
        Ok(_) => toast("success", "Plugin disabled", None)?,
        Err(error) => toast("error", "The plugin can't be enabled", Some(&error))?,
    }
    Ok(Redirect::back())
}

pub async fn trust(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    match manager::trust(&plugin, user.id, None).await {
        Ok(_) => toast(
            "success",
            "Plugin trusted",
            Some("Enable it to run its actions and hooks."),
        )?,
        Err(error) => toast("error", "The plugin can't be trusted", Some(&error))?,
    }
    Ok(Redirect::back())
}

pub async fn block(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    manager::block(&plugin, user.id, None).await?;
    toast("success", "Plugin blocked", None)?;
    Ok(Redirect::back())
}

/// Check for File Changes: validates the manifest again and compares the files' hashes with the
/// trusted ones.
pub async fn verify(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    let plugin = manager::validate(&plugin).await?;
    match plugin.integrity_status.as_str() {
        "verified" => toast("success", "No file changes", None)?,
        "changed" => toast(
            "warning",
            "The plugin's files changed",
            Some("Review the changes, then trust the plugin again to run it."),
        )?,
        _ => toast("warning", &label(&plugin.integrity_status), None)?,
    }
    Ok(Redirect::back())
}

/// Installs an official plugin, or updates it, from its newest release built for this host. Any
/// other plugin's update is downloaded for review first.
pub async fn install(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    let Some(listed) = official::official(&plugin.plugin_id).filter(|_| plugin.source_type == "official") else {
        let Some(repository) = plugin.repository.clone().filter(|_| updatable(&plugin)) else {
            toast("warning", "There's no update to install", None)?;
            return Ok(Redirect::back());
        };
        // An official plugin installed from a zip still updates from its own repository
        let repository =
            official::official(&plugin.plugin_id).map_or(repository, |listed| listed.repository.to_owned());
        return match installs::stage_release(&repository, Some(&plugin.plugin_id), user.id).await {
            Ok(review) => Ok(Redirect::to(format!("{}/{review}", install_pages::PATH))),
            Err(error) => {
                toast("error", "The update couldn't be downloaded", Some(&error.to_string()))?;
                Ok(Redirect::back())
            }
        };
    };
    let release = match official::latest_release(listed.repository, Some(listed.id)).await {
        Ok(Some(release)) => release,
        Ok(None) => {
            toast(
                "warning",
                "No release yet",
                Some("This plugin has no release built for this version of M3U Editor yet."),
            )?;
            return Ok(Redirect::back());
        }
        Err(error) => {
            toast("error", "The release couldn't be found", Some(&error.to_string()))?;
            return Ok(Redirect::back());
        }
    };
    match official::install(listed.id, &release, user.id).await {
        Ok(installed) => {
            let title = lang::get!(
                "Installed :name :version",
                name = installed.name,
                version = release.version
            );
            if installed.is_trusted() {
                toast("success", &title, None)?;
            } else {
                toast("warning", &title, Some("Review the plugin, then trust it to run it."))?;
            }
        }
        Err(error) => toast("error", "The plugin couldn't be installed", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Uninstall {
    purge: Option<bool>,
}

pub async fn uninstall(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Uninstall>,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    match installs::uninstall(&plugin, input.purge.unwrap_or(false)).await {
        Ok(()) => {
            toast("success", "Plugin uninstalled", None)?;
            Ok(Redirect::to(PATH))
        }
        Err(error) => {
            toast("error", "The plugin couldn't be uninstalled", Some(&error.to_string()))?;
            Ok(Redirect::back())
        }
    }
}

/// Checks the plugin's GitHub releases for a newer one now.
pub async fn check_updates(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    match official::check_for_update(&plugin).await {
        Ok(_) => {
            let plugin = manager::reload(plugin.id).await?;
            if plugin.has_update_available() {
                let version = plugin.latest_version.clone().unwrap_or_default();
                toast(
                    "success",
                    &lang::get!("Version :version is available", version = version),
                    None,
                )?;
            } else {
                toast("success", "This plugin is up to date", None)?;
            }
        }
        Err(error) => toast("error", "The update check failed", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

/// The posted body as an object.
fn posted(request: &Request) -> laravel::Result<Map<String, Value>> {
    request.json::<Map<String, Value>>()
}

/// Field errors as the form's validation errors.
fn invalid(errors: Vec<(String, String)>) -> laravel::Error {
    let mut invalid = InvalidInput::new();
    for (field, message) in errors {
        invalid.add(&field, message);
    }
    invalid.into()
}

pub async fn save_settings(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    let submitted = posted(&request)?;
    match manager::validate_fields(&plugin.settings_fields(), &submitted, user.id).await? {
        Ok(settings) => {
            manager::save_settings(&plugin, settings).await?;
            toast("success", "Saved", None)?;
            Ok(Redirect::back())
        }
        Err(errors) => Err(invalid(errors)),
    }
}

/// A manifest action: queues a run with the form's values as its payload.
pub async fn run_action(
    Authenticated(user): Authenticated<User>,
    Params((id, action)): Params<(i64, String)>,
    request: Request,
) -> laravel::Result<Redirect> {
    let plugin = find(&user, id).await?;
    let definition = plugin.action(&action).or_abort(404)?;
    if !plugin.can_run() {
        toast(
            "danger",
            "The plugin can't run",
            Some("Only an enabled, trusted plugin whose files are unchanged can run."),
        )?;
        return Ok(Redirect::back());
    }
    let fields = definition
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let payload = match manager::validate_fields(&fields, &posted(&request)?, user.id).await? {
        Ok(payload) => payload,
        Err(errors) => return Err(invalid(errors)),
    };
    let dry_run = definition.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let run = manager::queue_run(
        &plugin,
        manager::Kind::Action(action),
        Value::Object(payload),
        "manual",
        dry_run,
        Some(user.id),
    )
    .await?;
    toast("success", "Run queued", None)?;
    Ok(Redirect::to(format!("{PATH}/{}/runs/{run}", plugin.id)))
}
