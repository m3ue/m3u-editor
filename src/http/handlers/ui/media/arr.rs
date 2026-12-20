//! Sonarr & Radarr (`ArrIntegrationResource`, in the Media Servers cluster at
//! `/media-server-integrations/arr`): the list with its switches, Test Connection, Sync Profiles
//! & Folders and the deletes, and the create and edit form (the panel's slide-overs, a page each
//! here) with Test Connection & Discover and the webhook's test and registration. The servers'
//! requests are `crate::media::arr::Arr`'s.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Row, Table,
    TableFilter, Tone, Variant, fill_form, persistent_toast, toast,
};
use crate::media::arr::Arr;
use crate::models::{ArrIntegration, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

const PATH: &str = "/media-server-integrations/arr";
const SEARCHABLE: &[&str] = &["name", "url"];
const SORTABLE: &[&str] = &[
    "name",
    "enabled",
    "guest_enabled",
    "cache_enabled",
    "type",
    "last_test_at",
];
const TYPES: [(&str, &str); 2] = [("sonarr", "Sonarr"), ("radarr", "Radarr")];

pub(super) fn routes(route: &mut Router) {
    route.get(PATH, index);
    route.post(PATH, store);
    route.delete(PATH, destroy_selected);
    route.get(&format!("{PATH}/create"), create);
    route.post(&format!("{PATH}/{{record}}/discover"), discover);
    route.get(&format!("{PATH}/{{record}}/edit"), edit);
    route.put(&format!("{PATH}/{{record}}"), update);
    route.delete(&format!("{PATH}/{{record}}"), destroy);
    route.put(&format!("{PATH}/{{record}}/flags"), flags);
    route.post(&format!("{PATH}/{{record}}/test"), test);
    route.post(&format!("{PATH}/{{record}}/sync-profiles"), sync_profiles);
    route.post(&format!("{PATH}/{{record}}/webhook/test"), test_webhook);
    route.post(&format!("{PATH}/{{record}}/webhook/register"), register_webhook);
}

/// `canAccess()`.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

fn owned(user: &User) -> db::Builder<ArrIntegration> {
    ArrIntegration::query().filter(ArrIntegration::user_id.eq(user.id))
}

async fn find(user: &User, id: i64) -> laravel::Result<ArrIntegration> {
    access(user)?;
    owned(user).find(id).await?.or_abort(404)
}

/// `CachedContentDispatchService::isEnabled()`: caching is on in Settings.
async fn caching_enabled() -> laravel::Result<bool> {
    Ok(crate::config::cached_content_enabled() && GeneralSettings::load().await?.bool("enable_cache", false))
}

/// `getWebhookUrlAttribute()`.
fn webhook_url(request: &Request, integration: &ArrIntegration) -> Option<String> {
    integration
        .webhook_secret
        .as_deref()
        .filter(|secret| !secret.is_empty())
        .map(|secret| {
            format!(
                "{}/api/webhooks/arr/{secret}",
                crate::http::base_url::root_url(request).trim_end_matches('/')
            )
        })
}

fn type_label(kind: &str) -> String {
    TYPES
        .iter()
        .find(|(value, _)| *value == kind)
        .map_or_else(|| kind.to_owned(), |(_, label)| (*label).to_owned())
}

#[derive(Page)]
#[page("arr-integrations/Index")]
pub struct Index {
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ArrQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    r#type: Option<String>,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ArrQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let caching = caching_enabled().await?;
    let filters = vec![TableFilter::new(
        "type",
        "Type",
        TYPES.iter().map(|(value, label)| Choice::new(value, label)).collect(),
        query.r#type.clone(),
    )];
    let mut builder = owned(&user);
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(ArrIntegration::r#type.eq(kind));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("name".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Asc)),
        page: query.page,
    };
    let (integrations, sort, pagination) =
        resource::paginate(builder, &table_query, SEARCHABLE, SORTABLE, "id").await?;
    let rows = integrations
        .into_iter()
        .map(|integration| {
            let mut row = Row::new(integration.id.to_string())
                .cell("name", integration.name.clone())
                .cell("enabled", integration.enabled.unwrap_or(true))
                .cell("guest_enabled", integration.guest_enabled.unwrap_or(false))
                .cell("type", type_label(integration.r#type.as_deref().unwrap_or_default()))
                .cell("url", integration.url.clone())
                .cell("quality_profile_name", integration.quality_profile_name.clone())
                .placeholder("quality_profile_name", "-")
                .cell(
                    "last_test_at",
                    integration
                        .last_test_at
                        .map(|at| at.strftime("%b %-d, %Y %H:%M:%S").to_string()),
                )
                .placeholder("last_test_at", lang::get("Never"));
            if caching {
                row = row.cell("cache_enabled", integration.cache_enabled);
            }
            row
        })
        .collect();
    let mut columns = vec![
        Column::text("name", "Name").sortable(),
        Column::toggle("enabled", "Enabled", format!("{PATH}/{{key}}/flags")).sortable(),
        Column::toggle("guest_enabled", "Guest", format!("{PATH}/{{key}}/flags")).sortable(),
    ];
    if caching {
        columns.push(
            Column::toggle("cache_enabled", "Caching", format!("{PATH}/{{key}}/flags"))
                .tooltip("Send new cached titles here instead of downloading them from the provider.")
                .sortable(),
        );
    }
    columns.extend([
        Column::badge("type", "Type")
            .colors(&[("Sonarr", Tone::Info), ("Radarr", Tone::Warning)])
            .sortable(),
        Column::text("url", "URL"),
        Column::text("quality_profile_name", "Quality Profile").toggleable(),
        Column::text("last_test_at", "Last Tested").sortable().toggleable(),
    ]);
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns,
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "Add Sonarr / Radarr", format!("{PATH}/create"))
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group(
                "actions",
                "Actions",
                vec![
                    Action::post("test", "Test Connection", format!("{PATH}/{{key}}/test")).icon(Icon::Signal),
                    Action::post(
                        "sync_profiles",
                        "Sync Profiles & Folders",
                        format!("{PATH}/{{key}}/sync-profiles"),
                    )
                    .icon(Icon::RefreshCw),
                    Action::delete("delete", "Delete", format!("{PATH}/{{key}}")).confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", PATH).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters,
        empty: lang::get("No Sonarr or Radarr integrations"),
    }
    .offer_every_row_action();
    Ok(Index { table }.render())
}

#[derive(Page)]
#[page("arr-integrations/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// The API key: required on create, kept while left blank on edit.
fn api_key_field(editing: bool) -> Field {
    let field = Field::password("api_key", "API Key");
    if editing { field } else { field.required() }
}

/// The form (`form()`).
async fn form(request: &Request, integration: Option<&ArrIntegration>) -> laravel::Result<Form> {
    let caching = caching_enabled().await?;
    let record = integration.map_or_else(|| "create".to_owned(), |integration| integration.id.to_string());
    let editing = integration.is_some();
    let discover_help = "Click \"Test Connection & Discover\" above to load the options from the server.";

    let mut connection = vec![
        Field::text("name", "Display Name")
            .placeholder("e.g., Sonarr - 1080p TV")
            .placeholder_when("type", "radarr", "e.g., Radarr - 4K Movies")
            .required(),
        Field::select(
            "type",
            "Type",
            TYPES
                .iter()
                .map(|(value, label)| (value.to_string(), label.to_string())),
        )
        .required()
        .disabled(editing),
        Field::text("url", "Server URL")
            .placeholder("http://192.168.1.42:8989")
            .required()
            .column_span_full(),
        api_key_field(editing)
            .help(if editing {
                "Leave blank to keep the existing API key."
            } else {
                "Found in Sonarr/Radarr under Settings → General → API Key."
            })
            .column_span_full(),
        Field::buttons_row(
            "discover_actions",
            vec![
                FieldAction::new(
                    "discover",
                    "Test Connection & Discover",
                    format!("{PATH}/{record}/discover"),
                )
                .icon(Icon::Signal)
                .sends(&["type", "url", "api_key", "quality_profile_id", "root_folder_path"]),
            ],
        )
        .column_span_full(),
    ];
    // Until Test Connection & Discover lists the server's options, these offer the saved choice
    let saved_profile: Vec<(String, String)> = integration
        .and_then(|integration| {
            integration.quality_profile_id.map(|id| {
                (
                    id.to_string(),
                    integration
                        .quality_profile_name
                        .clone()
                        .unwrap_or_else(|| id.to_string()),
                )
            })
        })
        .into_iter()
        .collect();
    let saved_folder: Vec<(String, String)> = integration
        .and_then(|integration| integration.root_folder_path.clone())
        .map(|path| (path.clone(), path))
        .into_iter()
        .collect();
    connection.extend([
        Field::hidden("quality_profiles_options", json!([])),
        Field::hidden("root_folders_options", json!([])),
        Field::select("quality_profile_id", "Quality Profile", saved_profile)
            .options_from_field("quality_profiles_options")
            .help(discover_help),
        Field::select("root_folder_path", "Root Folder", saved_folder)
            .options_from_field("root_folders_options")
            .help(discover_help),
    ]);

    let mut options = vec![
        Field::toggle("guest_enabled", "Allow Guest Requests")
            .help("Let guests request content through this integration.")
            .info("Applies to any playlist that has content requests enabled.")
            .column_span_full(),
    ];
    if caching {
        options.extend([
            Field::toggle("cache_enabled", "Use for caching")
                .help("Send new cached titles here instead of downloading them from the provider.")
                .info("Applies to Cache Now and dynamic group caching on playlists that prefer media server sources. Titles already in the library are never changed or removed.")
                .column_span_full(),
            Field::toggle("cache_cleanup", "Remove after leaving dynamic groups")
                .help("Remove movies that dynamic group caching added here, files included, once they leave every dynamic group.")
                .info("Removal waits for the longest \"Keep after leaving (days)\" among your caching rules (at least 1 day). Only movies added while this is on are removed, never ones already in the library. Use Cache Now on a movie to keep it.")
                .visible_when("cache_enabled")
                .visible_when_equals("type", "radarr")
                .column_span_full(),
            Field::toggle("cache_failback", "Fail back to the provider")
                .help("Download from the provider instead when a title sent here fails or stalls.")
                .info("Kicks in when a movie or episode fails to download, or still isn't downloaded or downloading after 24 hours. The title is then unmonitored here. Nothing is ever deleted from the arr.")
                .visible_when("cache_enabled")
                .column_span_full(),
            Field::toggle("is_default_cache_target", "Default for automatic caching")
                .help("When more than one Sonarr/Radarr integration is enabled for caching, Cache Now and dynamic group caching send new titles here. Only one default is kept per type; turning this on turns it off for the others.")
                .info("Ignored while this is the only caching-enabled integration of its type, or while caching is off.")
                .visible_when("cache_enabled")
                .column_span_full(),
        ]);
    } else if crate::config::cached_content_enabled() {
        options.push(
            Field::display(
                "cache_enabled_locked",
                "Use for caching",
                "Turn on \"Enable cache\" in Settings > Cache to use this integration for caching.",
            )
            .column_span_full(),
        );
    }

    let mut sections = vec![
        FormSection::new(
            None,
            vec![
                Field::toggle("enabled", "Enabled")
                    .on()
                    .help("Disable to pause use of this integration without deleting it.")
                    .column_span_full(),
            ],
        ),
        FormSection::new(Some("Connection"), connection).columns(2),
        FormSection::new(Some("Options"), options).columns(1),
    ];
    if let Some(integration) = integration {
        sections.push(
            FormSection::new(
                Some("Webhook"),
                vec![
                    Field::text("webhook_url", "Webhook URL")
                        .copyable()
                        .disabled(true)
                        .help("Set \"On Grab\", \"On Download\", \"On Movie Added\", and \"On Manual Interaction Required\" triggers in Radarr/Sonarr.")
                        .column_span_full(),
                    Field::buttons_row(
                        "webhook_actions",
                        vec![
                            FieldAction::new("test_webhook", "Test Webhook", format!("{PATH}/{}/webhook/test", integration.id))
                                .icon(Icon::Signal),
                            FieldAction::new(
                                "register_webhook",
                                "Register Webhook",
                                format!("{PATH}/{}/webhook/register", integration.id),
                            )
                            .icon(Icon::Link)
                            .confirm(
                                "Register Webhook",
                                Some(&lang::trans(
                                    ":name will send queue updates to the Webhook URL shown here. It tests the URL first and saves nothing if it can't reach it.",
                                    &[("name", &integration.name.clone().unwrap_or_default())],
                                )),
                                "Confirm",
                            ),
                        ],
                    )
                    .column_span_full(),
                ],
            )
            .description("Add this URL as a notification in Radarr/Sonarr (Settings → Connect → Webhook) for real-time queue updates."),
        );
        let tested = integration
            .last_test_at
            .map(|at| at.strftime("%b %-d, %Y %H:%M:%S").to_string())
            .unwrap_or_else(|| lang::get("Never"));
        sections.push(
            FormSection::new(
                Some("Status"),
                vec![
                    Field::display("last_test_display", "Last Tested", &tested),
                    Field::display(
                        "quality_profile_display",
                        "Active Quality Profile",
                        integration.quality_profile_name.as_deref().unwrap_or("-"),
                    ),
                ],
            )
            .columns(2),
        );
    }

    let mut values = BTreeMap::from([
        ("enabled".to_owned(), json!(true)),
        ("type".to_owned(), json!("sonarr")),
        ("guest_enabled".to_owned(), json!(false)),
        ("cache_enabled".to_owned(), json!(false)),
        ("cache_cleanup".to_owned(), json!(false)),
        ("cache_failback".to_owned(), json!(false)),
        ("is_default_cache_target".to_owned(), json!(false)),
        ("api_key".to_owned(), json!("")),
        ("quality_profiles_options".to_owned(), json!([])),
        ("root_folders_options".to_owned(), json!([])),
    ]);
    if let Some(integration) = integration {
        values.extend([
            ("name".to_owned(), json!(integration.name)),
            ("type".to_owned(), json!(integration.r#type)),
            ("url".to_owned(), json!(integration.url)),
            ("enabled".to_owned(), json!(integration.enabled.unwrap_or(true))),
            (
                "guest_enabled".to_owned(),
                json!(integration.guest_enabled.unwrap_or(false)),
            ),
            ("cache_enabled".to_owned(), json!(integration.cache_enabled)),
            ("cache_cleanup".to_owned(), json!(integration.cache_cleanup)),
            ("cache_failback".to_owned(), json!(integration.cache_failback)),
            (
                "is_default_cache_target".to_owned(),
                json!(integration.is_default_cache_target),
            ),
            (
                "quality_profile_id".to_owned(),
                json!(integration.quality_profile_id.map(|id| id.to_string())),
            ),
            ("root_folder_path".to_owned(), json!(integration.root_folder_path)),
            ("webhook_url".to_owned(), json!(webhook_url(request, integration))),
        ]);
    }
    let (url, method, submit) = match integration {
        Some(integration) => (format!("{PATH}/{}", integration.id), Method::Put, "Save changes"),
        None => (PATH.to_owned(), Method::Post, "Create"),
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("arr", "Sonarr/Radarr", sections)],
        values,
        submit_label: submit.to_owned(),
    })
}

pub async fn create(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Edit {
        title: lang::get("Add Sonarr / Radarr"),
        actions: Vec::new(),
        form: form(&request, None).await?,
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let integration = find(&user, id).await?;
    Ok(Edit {
        title: integration.name.clone().unwrap_or_default(),
        actions: vec![
            Action::delete("delete", "Delete", format!("{PATH}/{}?to=index", integration.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&request, Some(&integration)).await?,
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct ArrForm {
    #[validate(required, max_length(255), label = "Display Name")]
    name: String,
    #[serde(default)]
    r#type: Option<String>,
    #[validate(required, max_length(255), url, label = "Server URL")]
    url: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    quality_profile_id: Option<Value>,
    #[serde(default)]
    root_folder_path: Option<String>,
    #[serde(default)]
    quality_profiles_options: Option<Value>,
    enabled: Sometimes<bool>,
    guest_enabled: Sometimes<bool>,
    cache_enabled: Sometimes<bool>,
    cache_cleanup: Sometimes<bool>,
    cache_failback: Sometimes<bool>,
    is_default_cache_target: Sometimes<bool>,
}

fn message(key: &str, label: &str) -> String {
    lang::trans(key, &[("attribute", &lang::get(label))])
}

/// An id sent as a number or a string.
fn id_of(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The checked form's columns.
fn prepare(input: ArrForm, existing: Option<&ArrIntegration>) -> laravel::Result<Values> {
    let mut errors = InvalidInput::new();
    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("url", input.url.trim().to_owned());
    if existing.is_none() {
        match input
            .r#type
            .as_deref()
            .filter(|kind| TYPES.iter().any(|(value, _)| value == kind))
        {
            Some(kind) => values = values.set("type", kind.to_owned()),
            None => {
                errors.add("type", message("The :attribute field is required.", "Type"));
            }
        }
    }
    match input.api_key.as_deref().map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => values = values.set("api_key", crypt::encrypt_string(key)?),
        None if existing.is_none() => {
            errors.add("api_key", message("The :attribute field is required.", "API Key"));
        }
        None => {}
    }
    let profile = id_of(input.quality_profile_id.as_ref());
    values = values.set("quality_profile_id", profile.map(|id| id as i32));
    // `afterStateUpdated()` keeps the picked profile's name
    let discovered = input
        .quality_profiles_options
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|option| {
                    profile.is_some_and(|id| option.get("value").and_then(Value::as_str) == Some(&id.to_string()))
                })
                .and_then(|option| option.get("label").and_then(Value::as_str))
                .map(str::to_owned)
        });
    let name = match (profile, discovered) {
        (None, _) => None,
        (Some(_), Some(name)) => Some(name),
        (Some(id), None) => existing
            .filter(|existing| existing.quality_profile_id == Some(id as i32))
            .and_then(|existing| existing.quality_profile_name.clone()),
    };
    values = values.set("quality_profile_name", name);
    values = values.set(
        "root_folder_path",
        input.root_folder_path.filter(|path| !path.is_empty()),
    );
    for (column, value) in [
        ("enabled", input.enabled),
        ("guest_enabled", input.guest_enabled),
        ("cache_enabled", input.cache_enabled),
        ("cache_cleanup", input.cache_cleanup),
        ("cache_failback", input.cache_failback),
        ("is_default_cache_target", input.is_default_cache_target),
    ] {
        if let Sometimes::Present(on) = value {
            values = values.set(column, on);
        }
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    Ok(values)
}

/// The model's `saved` hook: at most one default cache target per user and type.
async fn keep_one_default(id: i64) -> laravel::Result<()> {
    let Some(integration) = ArrIntegration::query().find(id).await? else {
        return Ok(());
    };
    if integration.is_default_cache_target {
        db::table("arr_integrations")
            .filter(
                col("user_id").eq(integration.user_id)
                    & col("type").eq(integration.r#type.clone())
                    & col("id").ne(integration.id)
                    & col("is_default_cache_target").eq(true),
            )
            .update(Values::new().set("is_default_cache_target", false))
            .await?;
    }
    Ok(())
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ArrForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let values = prepare(input, None)?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table("arr_integrations")
        .insert_get_id(
            values
                .set("user_id", user.id)
                .set("webhook_secret", laravel::str::uuid().to_string())
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    keep_one_default(id).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{PATH}/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ArrForm>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let values = prepare(input, Some(&integration))?;
    db::table("arr_integrations")
        .filter(col("id").eq(integration.id))
        .update(values.set("updated_at", fresh_timestamp().await?))
        .await?;
    keep_one_default(integration.id).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
    guest_enabled: Option<bool>,
    cache_enabled: Option<bool>,
}

pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let mut values = Values::new().set("updated_at", fresh_timestamp().await?);
    if let Some(on) = input.enabled {
        values = values.set("enabled", on);
    }
    if let Some(on) = input.guest_enabled {
        values = values.set("guest_enabled", on);
    }
    if let Some(on) = input.cache_enabled
        && caching_enabled().await?
    {
        values = values.set("cache_enabled", on);
    }
    db::table("arr_integrations")
        .filter(col("id").eq(integration.id))
        .update(values)
        .await?;
    Ok(Redirect::back())
}

/// `last_test_at`, now.
async fn mark_tested(id: i64) -> laravel::Result<()> {
    db::table("arr_integrations")
        .filter(col("id").eq(id))
        .update(Values::new().set("last_test_at", fresh_timestamp().await?))
        .await?;
    Ok(())
}

/// The record's Test Connection.
pub async fn test(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    match Arr::make(&integration)?.status().await {
        Ok(version) => {
            mark_tested(integration.id).await?;
            toast(
                "success",
                "Connection Successful",
                Some(&lang::trans(
                    "Connected to :name (v:version)",
                    &[
                        ("name", &integration.name.clone().unwrap_or_default()),
                        ("version", &version),
                    ],
                )),
            )?;
        }
        Err(error) => toast("error", "Connection Failed", Some(&error))?,
    }
    Ok(Redirect::back())
}

/// Which of the quality profiles and root folders couldn't be read, and why, so a server that's
/// down isn't reported as one with nothing set up.
fn unread<P, F>(profiles: &Result<P, String>, folders: &Result<F, String>) -> Option<String> {
    match (profiles, folders) {
        (Err(error), Err(_)) => Some(lang::trans(
            "The quality profiles and root folders could not be read: :error",
            &[("error", error)],
        )),
        (Err(error), Ok(_)) => Some(lang::trans(
            "The quality profiles could not be read: :error",
            &[("error", error)],
        )),
        (Ok(_), Err(error)) => Some(lang::trans(
            "The root folders could not be read: :error",
            &[("error", error)],
        )),
        (Ok(_), Ok(_)) => None,
    }
}

/// Sync Profiles & Folders: the first profile and folder saved where none is set. A list that
/// couldn't be read sets nothing and is named in the toast: both failing is a failed sync.
pub async fn sync_profiles(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let arr = Arr::make(&integration)?;
    let profiles_read = arr.quality_profiles().await;
    let folders_read = arr.root_folders().await;
    let failure = unread(&profiles_read, &folders_read);
    if profiles_read.is_err() && folders_read.is_err() {
        toast("error", "Sync Failed", failure.as_deref())?;
        return Ok(Redirect::back());
    }
    let profiles = profiles_read.unwrap_or_default();
    let folders = folders_read.unwrap_or_default();
    let mut values = Values::new();
    let mut changed = false;
    if let Some((id, name)) = profiles.first()
        && integration.quality_profile_id.is_none()
    {
        values = values
            .set("quality_profile_id", *id as i32)
            .set("quality_profile_name", name.clone());
        changed = true;
    }
    if let Some(path) = folders.first()
        && integration.root_folder_path.as_deref().is_none_or(str::is_empty)
    {
        values = values.set("root_folder_path", path.clone());
        changed = true;
    }
    if changed {
        db::table("arr_integrations")
            .filter(col("id").eq(integration.id))
            .update(values)
            .await?;
    }
    let found = lang::trans(
        "Found :profiles profiles and :folders root folders.",
        &[("profiles", &profiles.len()), ("folders", &folders.len())],
    );
    match failure {
        Some(failure) => toast("warning", "Partially Synced", Some(&format!("{failure}. {found}")))?,
        None => toast("success", "Synced", Some(&found))?,
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct DiscoverInput {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    quality_profile_id: Option<Value>,
    #[serde(default)]
    root_folder_path: Option<String>,
}

/// Test Connection & Discover: tests the form's connection (the saved API key while the field
/// is blank) and lists the server's quality profiles and root folders, picking the first of
/// each while none is set.
pub async fn discover(
    Authenticated(user): Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<DiscoverInput>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let saved = match record.parse::<i64>() {
        Ok(id) => Some(find(&user, id).await?),
        Err(_) => None,
    };
    let api_key = match input.api_key.as_deref().map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => Some(crypt::encrypt_string(key)?),
        None => saved.as_ref().and_then(|saved| saved.api_key.clone()),
    };
    let kind = input
        .r#type
        .clone()
        .filter(|kind| !kind.is_empty())
        .or_else(|| saved.as_ref().and_then(|saved| saved.r#type.clone()));
    let url = input.url.clone().filter(|url| !url.is_empty());
    let (Some(kind), Some(url), Some(api_key)) = (kind, url, api_key) else {
        toast(
            "error",
            "Validation Error",
            Some("Please fill in Type, URL, and API Key before testing."),
        )?;
        return Ok(Redirect::back());
    };
    let temporary = ArrIntegration {
        id: 0,
        name: None,
        r#type: Some(kind),
        user_id: Some(user.id),
        enabled: Some(true),
        guest_enabled: Some(false),
        url: Some(url),
        api_key: Some(api_key),
        quality_profile_id: None,
        quality_profile_name: None,
        root_folder_path: None,
        last_test_at: None,
        webhook_secret: None,
        cache_enabled: false,
        cache_cleanup: false,
        cache_failback: false,
        is_default_cache_target: false,
        __connection: Default::default(),
    };
    let arr = Arr::make(&temporary)?;
    let version = match arr.status().await {
        Ok(version) => version,
        Err(error) => {
            toast("error", "Connection Failed", Some(&error))?;
            return Ok(Redirect::back());
        }
    };
    let profiles_read = arr.quality_profiles().await;
    let folders_read = arr.root_folders().await;
    let failure = unread(&profiles_read, &folders_read);
    let profiles = profiles_read.unwrap_or_default();
    let folders = folders_read.unwrap_or_default();
    let mut filled = BTreeMap::from([
        (
            "quality_profiles_options".to_owned(),
            json!(
                profiles
                    .iter()
                    .map(|(id, name)| Choice::new(&id.to_string(), name))
                    .collect::<Vec<_>>()
            ),
        ),
        (
            "root_folders_options".to_owned(),
            json!(folders.iter().map(|path| Choice::new(path, path)).collect::<Vec<_>>()),
        ),
    ]);
    if id_of(input.quality_profile_id.as_ref()).is_none()
        && let Some((id, _)) = profiles.first()
    {
        filled.insert("quality_profile_id".to_owned(), json!(id.to_string()));
    }
    if input.root_folder_path.as_deref().is_none_or(str::is_empty)
        && let Some(path) = folders.first()
    {
        filled.insert("root_folder_path".to_owned(), json!(path));
    }
    fill_form(filled)?;
    if let Some(saved) = &saved {
        mark_tested(saved.id).await?;
    }
    let found = lang::trans(
        "Connected to v:version - found :p profiles, :f folders.",
        &[("version", &version), ("p", &profiles.len()), ("f", &folders.len())],
    );
    match failure {
        Some(failure) => toast("warning", "Connection Successful", Some(&format!("{found} {failure}.")))?,
        None => toast("success", "Connection Successful", Some(&found))?,
    }
    Ok(Redirect::back())
}

/// `webhookNotification()`: a failure says the arr must reach the URL.
fn webhook_toast(
    result: Result<(), String>,
    integration: &ArrIntegration,
    success: (&str, &str),
    failure: &str,
) -> laravel::Result<()> {
    let name = integration.name.clone().unwrap_or_default();
    match result {
        Ok(()) => toast("success", success.0, Some(&lang::trans(success.1, &[("name", &name)]))),
        Err(error) => {
            let hint = lang::trans(
                ":name must be able to reach the Webhook URL. If this page is open at localhost, open it at the app's LAN address and try again.",
                &[("name", &name)],
            );
            persistent_toast("error", failure, Some(format!("{error} {hint}").trim()))
        }
    }
}

pub async fn test_webhook(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let url = webhook_url(&request, &integration).or_abort(404)?;
    let result = Arr::make(&integration)?.test_webhook(&url).await;
    webhook_toast(
        result,
        &integration,
        ("Webhook test succeeded", ":name reached this app."),
        "Webhook test failed",
    )?;
    Ok(Redirect::back())
}

pub async fn register_webhook(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    let url = webhook_url(&request, &integration).or_abort(404)?;
    let result = Arr::make(&integration)?.register_webhook(&url).await;
    webhook_toast(
        result,
        &integration,
        ("Webhook registered", ":name will now send queue updates to this app."),
        "Could not register the webhook",
    )?;
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct AfterDeleteQuery {
    to: Option<String>,
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<AfterDeleteQuery>,
) -> laravel::Result<Redirect> {
    let integration = find(&user, id).await?;
    ArrIntegration::query()
        .filter(ArrIntegration::id.eq(integration.id))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(if query.to.as_deref() == Some("index") {
        Redirect::to(PATH)
    } else {
        Redirect::back()
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(&user).filter(ArrIntegration::id.is_in(ids)).delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
