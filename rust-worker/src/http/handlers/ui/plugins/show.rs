//! A plugin's page (`EditPlugin`): its details, Enable / Disable, Trust, Block and Check for File
//! Changes, its manifest's actions (each a form that queues a run), its settings form, and its
//! runs (`RunsRelationManager`).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value};

use super::{PATH, STATE_COLORS, find, label, ready, tone};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Detail, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableQuery,
    Variant, toast,
};
use crate::models::{ExtensionPlugin, ExtensionPluginRun, User};
use crate::plugins::{manager, manifest};
use crate::support::lang;

#[derive(Page)]
#[page("plugins/Show")]
pub struct Show {
    title: String,
    description: Option<String>,
    actions: Vec<Action>,
    details: Vec<Detail>,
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

/// The page's header actions: the manifest's actions, while it can run, then the switches.
async fn header_actions(plugin: &ExtensionPlugin, user_id: i64) -> laravel::Result<Vec<Action>> {
    let base = format!("{PATH}/{}", plugin.id);
    let mut actions = Vec::new();
    if plugin.can_run() {
        for definition in plugin.action_definitions() {
            let id = text(&definition, "id", "");
            if id.is_empty() {
                continue;
            }
            let mut action =
                Action::post(id, text(&definition, "label", id), format!("{base}/actions/{id}")).icon(Icon::CirclePlay);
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
                .icon(Icon::CirclePlay)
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
    if !plugin.is_trusted() || plugin.integrity_status != "verified" {
        let description = lang::trans(
            "Trusting runs this plugin's code with these permissions:\n:permissions",
            &[("permissions", &permissions)],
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
            |(name, description)| format!("{name}: {}", lang::get(description)),
        )
}

/// The infolist.
fn details(plugin: &ExtensionPlugin) -> Vec<Detail> {
    let list = |names: Vec<String>| {
        if names.is_empty() {
            "-".to_owned()
        } else {
            names.join(", ")
        }
    };
    let mut details = vec![
        Detail::text("Plugin ID", plugin.plugin_id.clone()),
        Detail::text("Version", plugin.version.clone().unwrap_or_else(|| "-".to_owned())),
        Detail::text(
            "API Version",
            plugin.api_version.clone().unwrap_or_else(|| "-".to_owned()),
        ),
        Detail::badge(
            "Validation",
            label(&plugin.validation_status),
            tone(&plugin.validation_status),
        ),
        Detail::badge("Trust", label(&plugin.trust_state), tone(&plugin.trust_state)),
        Detail::badge(
            "Integrity",
            label(&plugin.integrity_status),
            tone(&plugin.integrity_status),
        ),
        Detail::badge(
            "Installation",
            label(&plugin.installation_status),
            tone(&plugin.installation_status),
        ),
        Detail::boolean("Enabled", plugin.enabled),
        Detail::boolean("Available", plugin.available),
        Detail::text(
            "Permissions",
            list(
                plugin
                    .permission_names()
                    .iter()
                    .map(|name| permission_description(name))
                    .collect(),
            ),
        ),
        Detail::text("Hooks", list(plugin.hook_names())),
        Detail::text("Capabilities", list(plugin.capability_names())),
        Detail::text("Source", label(&plugin.source_type)),
        Detail::text("Path", plugin.path.clone().unwrap_or_else(|| "-".to_owned())),
    ];
    if let Some(reason) = plugin.trust_reason.clone().filter(|reason| !reason.is_empty()) {
        details.push(Detail::text("Trust Reason", reason));
    }
    let errors: Vec<String> = plugin
        .validation_errors
        .as_ref()
        .and_then(Value::as_array)
        .map(|errors| errors.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    if !errors.is_empty() {
        details.push(Detail::text("Validation Errors", errors.join("\n")));
    }
    details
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
        filters: Vec::new(),
        empty: lang::get("No runs yet"),
    })
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let plugin = find(&user, id).await?;
    let fields = plugin.settings_fields();
    let settings = if fields.is_empty() {
        None
    } else {
        Some(Form {
            url: format!("{PATH}/{}/settings", plugin.id),
            method: Method::Put,
            tabs: vec![FormTab::new("settings", "Settings", sections(&fields, user.id).await?)],
            values: values(&fields, &manager::settings_for(&plugin)),
            submit_label: lang::get("Save settings"),
        })
    };
    Ok(Show {
        title: plugin.name.clone(),
        description: plugin.description.clone(),
        actions: header_actions(&plugin, user.id).await?,
        details: details(&plugin),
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
