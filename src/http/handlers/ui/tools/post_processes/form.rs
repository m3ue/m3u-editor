//! A post process's create and edit form (`PostProcessResource::getForm()`): its event, the
//! URL, local script or email it runs with their options, and its conditions. The edit page
//! adds what it's assigned to (`ProcessesRelationManager`) and its logs
//! (`LogsRelationManager`), a tab each below the form.

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::model::model;
use laravel::prelude::*;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use super::{Process, access, date, find};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableQuery, TableTab,
    Tone, toast,
};
use crate::models::User;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// A post process's form page.
#[derive(Page)]
#[page("post-processes/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// What it's assigned to, or its logs, once it's saved.
    table: Option<Table>,
}

/// `PostProcess`'s events, with their labels.
const EVENTS: [(&str, &str); 5] = [
    ("synced", "Synced"),
    ("vod_stream_files_synced", "VOD Stream Files Synced"),
    ("series_stream_files_synced", "Series Stream Files Synced"),
    ("created", "Created"),
    ("deleted", "Deleted"),
];

/// `variableOptions()`: the values a variable, export or condition reads.
const VARIABLES: [(&str, &str); 18] = [
    ("id", "ID"),
    ("uuid", "UUID"),
    ("name", "Name"),
    ("url", "URL"),
    ("status", "Status"),
    ("time", "Sync time"),
    ("added_groups", "# Groups added (Playlist only)"),
    ("removed_groups", "# Groups removed (Playlist only)"),
    ("added_categories", "# Categories added (Playlist only)"),
    ("removed_categories", "# Categories removed (Playlist only)"),
    ("added_channels", "# Channels added (Playlist only)"),
    ("removed_channels", "# Channels removed (Playlist only)"),
    ("added_group_names", "Group names added (Playlist only)"),
    ("removed_group_names", "Group names removed (Playlist only)"),
    ("added_category_names", "Category names added (Playlist only)"),
    ("removed_category_names", "Category names removed (Playlist only)"),
    ("added_channel_names", "Channel names added (Playlist only)"),
    ("removed_channel_names", "Channel names removed (Playlist only)"),
];

/// The conditions' operators, with their labels.
const OPERATORS: [(&str, &str); 14] = [
    ("equals", "Equals"),
    ("not_equals", "Not equals"),
    ("greater_than", "Greater than"),
    ("less_than", "Less than"),
    ("greater_than_or_equal", "Greater than or equal"),
    ("less_than_or_equal", "Less than or equal"),
    ("contains", "Contains"),
    ("not_contains", "Does not contain"),
    ("starts_with", "Starts with"),
    ("ends_with", "Ends with"),
    ("is_true", "Is true"),
    ("is_false", "Is false"),
    ("is_empty", "Is empty"),
    ("is_not_empty", "Is not empty"),
];

/// The operators that compare against no value.
const UNARY: [&str; 4] = ["is_true", "is_false", "is_empty", "is_not_empty"];

/// The `metadata` keys the form edits as fields of their own; the column's other keys keep.
const METADATA: [&str; 13] = [
    "send_failed",
    "local",
    "path",
    "post",
    "headers",
    "no_body",
    "json_body",
    "post_vars",
    "script_vars",
    "subject",
    "body",
    "email_vars",
    "conditions",
];

/// The item types a post process is assigned to, as their `processable_type` morphs.
const PLAYLIST_MORPH: &str = "playlist";
const EPG_MORPH: &str = "App\\Models\\Epg";

fn pairs(options: &[(&str, &str)]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

fn variable_select(name: &str, label: &str, help: &str) -> Field {
    Field::select(name, label, pairs(&VARIABLES)).required().help(help)
}

async fn form(user: &User, process: Option<&Process>, root: &str) -> laravel::Result<Form> {
    let mut types = vec![Choice::new("url", "URL").icon(Icon::Link)];
    // Local scripts run on the server, so only admins can pick them (the worker's
    // post-process run enforces the same rule)
    if user.is_admin {
        types.push(Choice::new("path", "Local file").icon(Icon::FileText));
    }
    types.push(Choice::new("email", "Email").icon(Icon::Mail));
    let url = || json!("url");
    let configuration = vec![
        Field::toggle("enabled", "Enabled").help("Enable this post process"),
        Field::toggle("send_failed", "Process failed")
            .help("Process on failed syncs too (default is only successful syncs)."),
        Field::text("name", "Name")
            .required()
            .help("A descriptive name for this post process."),
        Field::select("event", "Event", pairs(&EVENTS))
            .required()
            .help("The event that will trigger this post process. \"VOD/Series Stream Files Synced\" fires after the respective .strm file sync completes (requires .strm sync to be enabled on the playlist)."),
        Field::buttons("local", "Type", types)
            .required()
            .help("Select whether to send a request to a URL, execute a local script, or send an email.")
            .column_span_full(),
        Field::text("path", "Url")
            .required()
            .label_when("local", "path", "Path")
            .label_when("local", "email", "Email")
            .placeholder(&format!("{root}/webhook/test"))
            .placeholder_when("local", "path", "/var/www/html/custom_script")
            .placeholder_when("local", "email", "user@example.com")
            .help("The URL to your webhook endpoint.")
            .help_when_all(&[("local", json!("path"))], "The path to your local script.")
            .help_when_all(&[("local", json!("email"))], "The email address to send notifications to.")
            .column_span(2),
    ];
    let request = vec![
        Field::buttons(
            "post",
            "Request type",
            vec![
                Choice::new("0", "GET").icon(Icon::Download),
                Choice::new("1", "POST").icon(Icon::Upload),
            ],
        )
        .required()
        .help("Send as GET or POST request.")
        .column_span_full(),
        Field::repeater(
            "headers",
            "Custom Headers",
            vec![
                Field::text("header_name", "Header name")
                    .required()
                    .placeholder("Authorization")
                    .help("Name of the HTTP header. Emby uses X-Emby-Token. Jellyfin 10.8+ uses Authorization with the value MediaBrowser Token=\"API_KEY\"."),
                Field::text("header_value", "Header value")
                    .required()
                    .placeholder("your-api-key-here")
                    .help("Value for this header."),
            ],
            2,
        )
        .repeater_items("Add header", &["header_name"], "New header", BTreeMap::new())
        .column_span_full(),
        Field::toggle("no_body", "Send without body")
            .help("When enabled, the POST request will be sent without any body content. Useful for APIs that only need a POST trigger (e.g., Emby/Jellyfin scheduled tasks).")
            .visible_when_equals("post", "1"),
        Field::toggle("json_body", "Send as JSON body")
            .help("When enabled, variables will be sent as a JSON body instead of form data. Only applies to POST requests.")
            .visible_when_equals("post", "1")
            .hidden_when_all(&[("no_body", json!(true))]),
        Field::repeater(
            "post_vars",
            "GET/POST variables",
            vec![
                Field::text("variable_name", "Variable name")
                    .required()
                    .placeholder("variable_name")
                    .help("Name of the variable to send as GET/POST variable to your webhook URL."),
                variable_select("value", "Value", "Value to use for this variable."),
            ],
            2,
        )
        .repeater_items("Add GET/POST variable", &["variable_name"], "New variable", BTreeMap::new())
        .hidden_when_all(&[("post", json!("1")), ("no_body", json!(true))])
        .column_span_full(),
    ];
    let script = vec![
        Field::repeater(
            "script_vars",
            "Export variables",
            vec![
                Field::text("export_name", "Export name")
                    .required()
                    .placeholder("VARIABLE_NAME")
                    .help("Name of the variable to export. Example: VARIABLE_NAME can be used as $VARIABLE_NAME in your script."),
                variable_select("value", "Value", "Value to use for this variable."),
            ],
            2,
        )
        .repeater_items("Add named export", &["export_name"], "New export", BTreeMap::new())
        .column_span_full(),
    ];
    let email = vec![
        Field::text("subject", "Email Subject")
            .help("Subject line for the email (optional).")
            .column_span_full(),
        Field::textarea("body", "Email Body")
            .help("Body content for the email (optional).")
            .column_span_full(),
        Field::repeater(
            "email_vars",
            "Email variables",
            vec![variable_select("value", "Value", "Value to include in the email.").column_span_full()],
            2,
        )
        .repeater_items("Add variable", &["value"], "New variable", BTreeMap::new())
        .column_span_full(),
    ];
    let conditions = vec![
        Field::repeater(
            "conditions",
            "Conditions",
            vec![
                variable_select("field", "Field", "Field to check condition against."),
                Field::select("operator", "Condition", pairs(&OPERATORS))
                    .required()
                    .help("Condition to check."),
                Field::text("value", "Value")
                    .help("Value to compare against (not needed for true/false/empty conditions).")
                    .hidden_when_all(&[("operator", json!(UNARY))]),
            ],
            3,
        )
        .repeater_items("Add condition", &["field"], "New condition", BTreeMap::new())
        .help("Add conditions that must be met for this post process to execute. All conditions must be true for execution.")
        .column_span_full(),
    ];
    let sections = vec![
        FormSection::new(Some("Configuration"), configuration).columns(2),
        FormSection::new(Some("Request Options"), request)
            .columns(2)
            .visible_when_equals("local", url()),
        FormSection::new(Some("Script Options"), script).visible_when_equals("local", json!("path")),
        FormSection::new(Some("Email Options"), email)
            .columns(2)
            .visible_when_equals("local", json!("email")),
        FormSection::new(Some("Conditional Settings"), conditions),
    ];
    let (url, method, submit) = match process {
        Some(process) => (format!("/post-processes/{}", process.id), Method::Put, "Save changes"),
        None => ("/post-processes".to_owned(), Method::Post, "Create"),
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("process", "Post Process", sections)],
        values: values(process),
        submit_label: submit.to_owned(),
    })
}

/// A JSON value as the form's list of objects (an absent or odd value is none).
fn list(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Array(items)) => Value::Array(items.clone()),
        _ => json!([]),
    }
}

/// A metadata flag (`true`, `1` or `"1"`).
fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(number)) => number.as_i64() == Some(1),
        Some(Value::String(text)) => text == "1" || text == "true",
        _ => false,
    }
}

/// The form's values: a new post process's defaults, else the record's.
fn values(process: Option<&Process>) -> BTreeMap<String, Value> {
    let Some(process) = process else {
        return BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("send_failed".to_owned(), json!(false)),
            ("event".to_owned(), json!("synced")),
            ("local".to_owned(), json!("url")),
            ("post".to_owned(), json!("0")),
            ("no_body".to_owned(), json!(false)),
            ("json_body".to_owned(), json!(false)),
            ("headers".to_owned(), json!([])),
            ("post_vars".to_owned(), json!([])),
            ("script_vars".to_owned(), json!([])),
            ("email_vars".to_owned(), json!([])),
            ("conditions".to_owned(), json!([])),
        ]);
    };
    let metadata = process.metadata.as_object().cloned().unwrap_or_default();
    let text = |key: &str| json!(metadata.get(key).and_then(Value::as_str));
    BTreeMap::from([
        ("enabled".to_owned(), json!(process.enabled)),
        ("send_failed".to_owned(), json!(flag(metadata.get("send_failed")))),
        ("name".to_owned(), json!(process.name)),
        ("event".to_owned(), json!(process.event)),
        (
            "local".to_owned(),
            json!(metadata.get("local").and_then(Value::as_str).unwrap_or("url")),
        ),
        ("path".to_owned(), text("path")),
        (
            "post".to_owned(),
            json!(if flag(metadata.get("post")) { "1" } else { "0" }),
        ),
        ("headers".to_owned(), list(metadata.get("headers"))),
        ("no_body".to_owned(), json!(flag(metadata.get("no_body")))),
        ("json_body".to_owned(), json!(flag(metadata.get("json_body")))),
        ("post_vars".to_owned(), list(metadata.get("post_vars"))),
        ("script_vars".to_owned(), list(metadata.get("script_vars"))),
        ("subject".to_owned(), text("subject")),
        ("body".to_owned(), text("body")),
        ("email_vars".to_owned(), list(metadata.get("email_vars"))),
        ("conditions".to_owned(), list(process.conditions.as_ref())),
    ])
}

/// The create page.
pub async fn create(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get("New post process"),
        actions: Vec::new(),
        form: form(&user, None, &crate::http::base_url::root_url(&request)).await?,
        table: None,
    }
    .render())
}

/// The table's query, with its tab.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct EditQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
}

/// The edit page.
pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<EditQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let process = find(&user, id).await?;
    let table = table(&user, &process, &query).await?;
    Ok(Edit {
        title: process.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/post-processes/{}", process.id)).confirm(
                "Delete Post Process",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&process), &crate::http::base_url::root_url(&request)).await?,
        table: Some(table),
    }
    .render())
}

/// What the post process is assigned to, or its logs.
async fn table(user: &User, process: &Process, query: &EditQuery) -> laravel::Result<Table> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let assigned = db::table("processables").filter(col("post_process_id").eq(process.id));
    let logged = db::table("post_process_logs").filter(col("post_process_id").eq(process.id));
    let tabs = vec![
        TableTab::new(
            "processes",
            "Assigned to",
            Some(Icon::Link),
            Some(assigned.count().await? as i64),
        ),
        TableTab::new(
            "logs",
            "Logs",
            Some(Icon::ScrollText),
            Some(logged.count().await? as i64),
        ),
    ];
    let active = query
        .active_tab
        .clone()
        .filter(|tab| tab == "logs")
        .unwrap_or_else(|| "processes".to_owned());
    let table_query = TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let base = format!("/post-processes/{}", process.id);
    if active == "logs" {
        let table_query = TableQuery {
            sort: table_query.sort.clone().or_else(|| Some("created_at".to_owned())),
            direction: table_query.direction.or(Some(resource::Direction::Desc)),
            ..table_query
        };
        let (logs, sort, pagination) = resource::paginate(
            crate::models::PostProcessLog::query()
                .filter(crate::models::PostProcessLog::post_process_id.eq(process.id)),
            &table_query,
            &["name", "message"],
            &["name", "status", "type", "created_at"],
            "id",
        )
        .await?;
        let rows = logs
            .into_iter()
            .map(|log| {
                Row::new(log.id.to_string())
                    .cell("name", log.name)
                    .cell("status", log.status)
                    .cell("type", log.kind)
                    .cell("message", json!(log.message))
                    .cell("created_at", date(log.created_at, &date_format))
                    .actions(&["delete"])
            })
            .collect();
        return Ok(Table {
            tabs,
            active_tab: Some(active),
            columns: vec![
                Column::text("name", "Item Name").sortable().toggleable(),
                Column::badge("status", "Process Status")
                    .colors(&[
                        ("success", Tone::Success),
                        ("error", Tone::Danger),
                        ("skipped", Tone::Warning),
                    ])
                    .sortable()
                    .toggleable(),
                Column::badge("type", "Process Event").sortable().toggleable(),
                Column::text("message", "Process Message"),
                Column::text("created_at", "Ran at").sortable().toggleable(),
            ],
            rows,
            search: table_query.search().map(str::to_owned),
            searchable: true,
            sort,
            pagination,
            header_actions: Vec::new(),
            row_actions: vec![
                Action::delete("delete", "Delete", format!("{base}/logs/{{key}}"))
                    .icon_only()
                    .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            ],
            bulk_actions: vec![
                Action::delete("delete", "Delete selected", format!("{base}/logs")).confirm(
                    "Delete selected",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            ],
            record_action: None,
            poll: None,
            select_all: None,
            filters: Vec::new(),
            empty: "No logs".to_owned(),
        });
    }

    let (items, _, pagination) = resource::paginate(
        Processable::query().filter(Processable::post_process_id.eq(process.id)),
        &table_query,
        &[],
        &[],
        "id",
    )
    .await?;
    let ids_of = |morph: &str| -> Vec<i64> {
        items
            .iter()
            .filter(|item| item.processable_type == morph)
            .map(|item| item.processable_id)
            .collect()
    };
    let playlists = names("playlists", ids_of(PLAYLIST_MORPH)).await?;
    let epgs = names("epgs", ids_of(EPG_MORPH)).await?;
    let rows = items
        .into_iter()
        .map(|item| {
            let (kind, name) = match item.processable_type.as_str() {
                PLAYLIST_MORPH => ("Playlist", playlists.get(&item.processable_id)),
                EPG_MORPH => ("EPG", epgs.get(&item.processable_id)),
                _ => ("", None),
            };
            // `PivotNameColumn`: the item's name and what it is
            Row::new(item.id.to_string())
                .cell("name", name.cloned().unwrap_or_else(|| "-".to_owned()))
                .description("name", lang::get(kind))
                .cell("created_at", date(item.created_at, &date_format))
                .actions(&["remove"])
        })
        .collect();
    let playlist_options: Vec<Choice> = owned_names("playlists", user.id)
        .await?
        .into_iter()
        .map(|(id, name)| Choice::new(&id.to_string(), &name))
        .collect();
    let epg_options: Vec<Choice> = owned_names("epgs", user.id)
        .await?
        .into_iter()
        .map(|(id, name)| Choice::new(&id.to_string(), &name))
        .collect();
    Ok(Table {
        tabs,
        active_tab: Some(active),
        columns: vec![
            Column::text("name", "Model"),
            Column::text("created_at", "Created at").hidden(),
        ],
        rows,
        search: None,
        searchable: false,
        sort: None,
        pagination,
        header_actions: vec![
            Action::post("assign", "Assign processing to item", format!("{base}/processes"))
                .icon(Icon::Plus)
                .confirm("Assign processing to item", None, "Assign")
                .field(
                    Field::select(
                        "processable_type",
                        "Item type",
                        [
                            (PLAYLIST_MORPH.to_owned(), "Playlist".to_owned()),
                            (EPG_MORPH.to_owned(), "EPG".to_owned()),
                        ],
                    )
                    .required()
                    .default(PLAYLIST_MORPH)
                    .help("The type of item to assign this post process to."),
                )
                .field(
                    Field::select(
                        "playlist_id",
                        "Playlist",
                        playlist_options.into_iter().map(|choice| (choice.value, choice.label)),
                    )
                    .help("Select the Playlist you would like to assign this post process to.")
                    .visible_when_equals("processable_type", PLAYLIST_MORPH),
                )
                .field(
                    Field::select(
                        "epg_id",
                        "EPG",
                        epg_options.into_iter().map(|choice| (choice.value, choice.label)),
                    )
                    .help("Select the EPG you would like to assign this post process to.")
                    .visible_when_equals("processable_type", EPG_MORPH),
                ),
        ],
        row_actions: vec![
            Action::delete(
                "remove",
                "Remove post processing from item",
                format!("{base}/processes/{{key}}"),
            )
            .icon(Icon::CircleX)
            .icon_only()
            .confirm(
                "Remove post processing",
                Some("Remove post processing from item?"),
                "Remove post processing",
            ),
        ],
        bulk_actions: vec![
            Action::delete("remove", "Remove post processing", format!("{base}/processes"))
                .icon(Icon::CircleX)
                .confirm(
                    "Remove post processing",
                    Some("Remove post processing from selected item?"),
                    "Remove",
                ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "Not assigned to anything yet".to_owned(),
    })
}

/// The user's rows of a table, by name.
async fn owned_names(table: &str, user_id: i64) -> laravel::Result<Vec<(i64, String)>> {
    db::table(table)
        .select(["id", "name"])
        .filter(col("user_id").eq(user_id))
        .order_by(col("name").asc())
        .get()
        .await
}

/// The form.
#[laravel::input]
#[validate(anyone)]
pub struct ProcessForm {
    enabled: Option<bool>,
    send_failed: Option<bool>,
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    #[validate(required, label = "Event")]
    event: String,
    #[validate(required, label = "Type")]
    local: String,
    #[validate(required, max_length(255), label = "Url")]
    path: String,
    post: Option<String>,
    headers: Option<Vec<Map<String, Value>>>,
    no_body: Option<bool>,
    json_body: Option<bool>,
    post_vars: Option<Vec<Map<String, Value>>>,
    script_vars: Option<Vec<Map<String, Value>>>,
    #[validate(max_length(255), label = "Email Subject")]
    subject: Option<String>,
    body: Option<String>,
    email_vars: Option<Vec<Map<String, Value>>>,
    conditions: Option<Vec<Map<String, Value>>>,
}

fn message(rule: &str, attribute: &str) -> String {
    lang::trans(rule, &[("attribute", &lang::get(attribute))])
}

/// A repeater item's text value.
fn item_text<'a>(item: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

/// `alpha_dash` and `ascii`: letters, numbers, dashes and underscores.
fn alpha_dash(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The columns the form saves, merged into the stored metadata (its other keys kept), once its
/// checks pass.
fn saved(user: &User, input: ProcessForm, stored: Option<&Value>) -> laravel::Result<Values> {
    let mut errors = InvalidInput::new();
    if !EVENTS.iter().any(|(value, _)| *value == input.event) {
        errors.add("event", message("The selected :attribute is invalid.", "Event"));
    }
    let allowed: &[&str] = if user.is_admin {
        &["url", "path", "email"]
    } else {
        &["url", "email"]
    };
    if !allowed.contains(&input.local.as_str()) {
        errors.add("local", message("The selected :attribute is invalid.", "Type"));
    }
    let path = input.path.trim().to_owned();
    let label = match input.local.as_str() {
        "path" => "Path",
        "email" => "Email",
        _ => "Url",
    };
    match input.local.as_str() {
        "email" => {
            let valid = path.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
            }) && !path.contains(char::is_whitespace);
            if !valid {
                errors.add(
                    "path",
                    message("The :attribute field must be a valid email address.", label),
                );
            }
        }
        // `CheckIfUrlOrLocalPath(urlOnly: true)`
        "url" => {
            let valid = path.starts_with("http")
                && path.contains("://")
                && laravel::http::client::reqwest::Url::parse(&path).is_ok_and(|url| url.host_str().is_some());
            if !path.starts_with("http") {
                errors.add("path", "Must be a valid URL");
            } else if !valid {
                errors.add("path", "Must be a valid url");
            }
        }
        // `CheckIfUrlOrLocalPath(localOnly: true)`
        "path" => {
            if path.starts_with("http") {
                errors.add("path", "Must be a valid local file path");
            } else if !std::path::Path::new(&path).exists() {
                errors.add(
                    "path",
                    "Must be a valid file path, unable to locate file at the provided path.",
                );
            }
        }
        _ => {}
    }
    let is_variable =
        |value: Option<&str>| value.is_some_and(|value| VARIABLES.iter().any(|(option, _)| *option == value));
    let headers = input.headers.unwrap_or_default();
    for (index, header) in headers.iter().enumerate() {
        for (key, label) in [("header_name", "Header name"), ("header_value", "Header value")] {
            if item_text(header, key).is_none() {
                errors.add(
                    format!("headers.{index}.{key}"),
                    message("The :attribute field is required.", label),
                );
            }
        }
    }
    let post_vars = input.post_vars.unwrap_or_default();
    for (index, variable) in post_vars.iter().enumerate() {
        match item_text(variable, "variable_name") {
            None => {
                errors.add(
                    format!("post_vars.{index}.variable_name"),
                    message("The :attribute field is required.", "Variable name"),
                );
            }
            Some(name) if !alpha_dash(name) => {
                errors.add(
                    format!("post_vars.{index}.variable_name"),
                    message(
                        "The :attribute field must only contain letters, numbers, dashes, and underscores.",
                        "Variable name",
                    ),
                );
            }
            Some(_) => {}
        }
        if !is_variable(item_text(variable, "value")) {
            errors.add(
                format!("post_vars.{index}.value"),
                message("The :attribute field is required.", "Value"),
            );
        }
    }
    let script_vars = input.script_vars.unwrap_or_default();
    for (index, variable) in script_vars.iter().enumerate() {
        match item_text(variable, "export_name") {
            None => {
                errors.add(
                    format!("script_vars.{index}.export_name"),
                    message("The :attribute field is required.", "Export name"),
                );
            }
            Some(name) if !alpha_dash(name) => {
                errors.add(
                    format!("script_vars.{index}.export_name"),
                    message(
                        "The :attribute field must only contain letters, numbers, dashes, and underscores.",
                        "Export name",
                    ),
                );
            }
            Some(_) => {}
        }
        if !is_variable(item_text(variable, "value")) {
            errors.add(
                format!("script_vars.{index}.value"),
                message("The :attribute field is required.", "Value"),
            );
        }
    }
    let email_vars = input.email_vars.unwrap_or_default();
    for (index, variable) in email_vars.iter().enumerate() {
        if !is_variable(item_text(variable, "value")) {
            errors.add(
                format!("email_vars.{index}.value"),
                message("The :attribute field is required.", "Value"),
            );
        }
    }
    let conditions = input.conditions.unwrap_or_default();
    for (index, condition) in conditions.iter().enumerate() {
        if !is_variable(item_text(condition, "field")) {
            errors.add(
                format!("conditions.{index}.field"),
                message("The :attribute field is required.", "Field"),
            );
        }
        let operator = item_text(condition, "operator");
        if !operator.is_some_and(|operator| OPERATORS.iter().any(|(option, _)| *option == operator)) {
            errors.add(
                format!("conditions.{index}.operator"),
                message("The :attribute field is required.", "Condition"),
            );
        }
        if !operator.is_some_and(|operator| UNARY.contains(&operator)) && item_text(condition, "value").is_none() {
            errors.add(
                format!("conditions.{index}.value"),
                message("The :attribute field is required.", "Value"),
            );
        }
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    // Only the keys an item has fields for
    let keep = |items: Vec<Map<String, Value>>, keys: &[&str]| -> Value {
        Value::Array(
            items
                .into_iter()
                .map(|item| {
                    Value::Object(
                        keys.iter()
                            .map(|key| ((*key).to_owned(), item.get(*key).cloned().unwrap_or(Value::Null)))
                            .collect(),
                    )
                })
                .collect(),
        )
    };
    let mut metadata = stored.and_then(Value::as_object).cloned().unwrap_or_default();
    for key in METADATA {
        metadata.remove(key);
    }
    let post = input.post.as_deref() == Some("1");
    metadata.insert("send_failed".to_owned(), json!(input.send_failed.unwrap_or(false)));
    metadata.insert("local".to_owned(), json!(input.local));
    metadata.insert("path".to_owned(), json!(path));
    metadata.insert("post".to_owned(), json!(post));
    metadata.insert("headers".to_owned(), keep(headers, &["header_name", "header_value"]));
    metadata.insert("no_body".to_owned(), json!(input.no_body.unwrap_or(false)));
    metadata.insert("json_body".to_owned(), json!(input.json_body.unwrap_or(false)));
    metadata.insert("post_vars".to_owned(), keep(post_vars, &["variable_name", "value"]));
    metadata.insert("script_vars".to_owned(), keep(script_vars, &["export_name", "value"]));
    metadata.insert(
        "subject".to_owned(),
        json!(input.subject.filter(|subject| !subject.is_empty())),
    );
    metadata.insert("body".to_owned(), json!(input.body.filter(|body| !body.is_empty())));
    metadata.insert("email_vars".to_owned(), keep(email_vars, &["value"]));
    Ok(Values::new()
        .set("enabled", input.enabled.unwrap_or(true))
        .set("name", input.name.trim().to_owned())
        .set("event", input.event)
        .set("metadata", Value::Object(metadata))
        .set("conditions", keep(conditions, &["field", "operator", "value"])))
}

/// Create the post process, then on to its edit page to assign it.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ProcessForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let now = fresh_timestamp().await?;
    let values = saved(&user, input, None)?
        .set("user_id", user.id)
        .set("created_at", now)
        .set("updated_at", now);
    let id: i64 = db::table("post_processes").insert_get_id(values, "id").await?;
    toast(
        "success",
        "Post Process created",
        Some(&lang::get("You can now assign Playlists or EPGs.")),
    )?;
    Ok(Redirect::to(format!("/post-processes/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ProcessForm>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    let values = saved(&user, input, Some(&process.metadata))?.set("updated_at", fresh_timestamp().await?);
    Process::query()
        .filter(Process::id.eq(process.id))
        .update_values(values)
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// "Assign processing to item".
#[laravel::input]
#[validate(anyone)]
pub struct Assignment {
    #[validate(required, label = "Item type")]
    processable_type: String,
    playlist_id: Option<String>,
    epg_id: Option<String>,
}

pub async fn assign(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Assignment>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    let (table, field, label, picked) = match input.processable_type.as_str() {
        PLAYLIST_MORPH => ("playlists", "playlist_id", "Playlist", input.playlist_id),
        EPG_MORPH => ("epgs", "epg_id", "EPG", input.epg_id),
        _ => {
            return Err(InvalidInput::new()
                .with(
                    "processable_type",
                    message("The selected :attribute is invalid.", "Item type"),
                )
                .into());
        }
    };
    let item = picked.as_deref().and_then(|id| id.parse::<i64>().ok());
    let owned = match item {
        Some(item) => {
            db::table(table)
                .filter(col("id").eq(item) & col("user_id").eq(user.id))
                .exists()
                .await?
        }
        None => false,
    };
    let Some(item) = item.filter(|_| owned) else {
        return Err(InvalidInput::new()
            .with(field, message("The :attribute field is required.", label))
            .into());
    };
    let now = fresh_timestamp().await?;
    db::table("processables")
        .insert(
            Values::new()
                .set("post_process_id", process.id)
                .set("processable_type", input.processable_type)
                .set("processable_id", item)
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;
    toast("success", "Created", None)?;
    Ok(Redirect::back())
}

async fn unassign_ids(process: &Process, ids: Vec<i64>) -> laravel::Result<()> {
    db::table("processables")
        .filter(col("post_process_id").eq(process.id) & col("id").is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn unassign(
    Authenticated(user): Authenticated<User>,
    Params((id, item)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    unassign_ids(&process, vec![item]).await?;
    toast("success", "Removed", None)?;
    Ok(Redirect::back())
}

pub async fn unassign_selected(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    unassign_ids(&process, input.keys.iter().filter_map(|key| key.parse().ok()).collect()).await?;
    toast("success", "Removed", None)?;
    Ok(Redirect::back())
}

async fn delete_logs(process: &Process, ids: Vec<i64>) -> laravel::Result<()> {
    db::table("post_process_logs")
        .filter(col("post_process_id").eq(process.id) & col("id").is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy_log(
    Authenticated(user): Authenticated<User>,
    Params((id, item)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    delete_logs(&process, vec![item]).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_logs(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let process = find(&user, id).await?;
    delete_logs(&process, input.keys.iter().filter_map(|key| key.parse().ok()).collect()).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// Each id's name in a table.
async fn names(table: &str, ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(i64, String)> = db::table(table)
        .select(["id", "name"])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows.into_iter().collect())
}

/// A post process's assignment to a playlist or EPG.
#[model(table = "processables")]
struct Processable {
    id: i64,
    post_process_id: i64,
    processable_type: String,
    processable_id: i64,
    created_at: Option<laravel::time::Timestamp>,
}
