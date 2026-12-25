//! Installs (`PluginInstallReviewResource`): plugins uploaded as a zip or downloaded from a GitHub
//! repository's releases, each with a page showing what it may do before an admin installs it.

use laravel::auth::Authenticated;
use laravel::http::UploadedFile;
use laravel::prelude::*;
use laravel::validation::{Field as InputField, RuleError, ValidationRule};
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use super::show::{PluginEntry, described, entries};
use super::{PATH as PLUGINS, access, label, tone};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Icon, Row, Table, TableQuery, Tone, Variant, toast,
};
use crate::models::{PluginInstallReview, User};
use crate::plugins::{installs, manifest};
use laravel::lang;

pub(super) const PATH: &str = "/plugin-install-reviews";

#[derive(Page)]
#[page("plugins/Installs")]
pub struct Installs {
    actions: Vec<Action>,
    table: Table,
}

const STATUS_COLORS: &[(&str, Tone)] = &[
    ("Waiting for review", Tone::Warning),
    ("Installing", Tone::Info),
    ("Installed", Tone::Success),
    ("*", Tone::Gray),
];

/// A review's status as the pages read it.
fn status_label(status: &str) -> String {
    match status {
        "review_ready" => "Waiting for review".to_owned(),
        "approved" => "Installing".to_owned(),
        other => label(other),
    }
}

fn source_label(review: &PluginInstallReview) -> String {
    match &review.source_origin {
        Some(repository) => repository.clone(),
        None => review.archive_filename.clone().unwrap_or_else(|| "-".to_owned()),
    }
}

/// The two ways to add a plugin, on the Installs and Overview pages.
pub(super) fn add_actions() -> Vec<Action> {
    vec![
        Action::post("github", "Install from GitHub", format!("{PATH}/github"))
            .icon(Icon::Download)
            .variant(Variant::Default)
            .confirm(
                "Install from GitHub",
                Some("Downloads the repository's newest release built for this version of M3U Editor. You review it before it's installed."),
                "Review",
            )
            .field(
                Field::text("repository", "Repository")
                    .placeholder("owner/repo")
                    .help("The repository's name or its GitHub URL."),
            )
            .rules_from::<FromGithub>(),
        Action::post("upload", "Upload Plugin", format!("{PATH}/upload"))
            .icon(Icon::Upload)
            .confirm(
                "Upload Plugin",
                Some("Upload the plugin's zip, up to 50 MB. You review it before it's installed."),
                "Review",
            )
            .field(Field::file("archive", "Plugin zip", &[".zip", "application/zip"]))
            .rules_from::<Upload>(),
    ]
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    installs::recover_interrupted().await?;
    let query = TableQuery {
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        ..query
    };
    let (reviews, sort, pagination) = resource::paginate(
        PluginInstallReview::query(),
        &query,
        &["plugin_name", "plugin_id", "source_origin", "archive_filename"],
        &["plugin_name", "status", "created_at"],
        "id",
    )
    .await?;
    let rows = reviews
        .into_iter()
        .map(|review| {
            Row::new(review.id.to_string())
                .cell("plugin_name", name(&review))
                .description("plugin_name", review.plugin_id.clone().unwrap_or_default())
                .cell("plugin_version", review.plugin_version.clone())
                .placeholder("plugin_version", "-")
                .cell("source", source_label(&review))
                .cell("status", status_label(&review.status))
                .cell("validation_status", label(&review.validation_status))
                .cell(
                    "created_at",
                    review.created_at.map(|at| at.strftime("%b %-d, %Y %H:%M").to_string()),
                )
                .actions(if review.is_waiting() {
                    &["view", "discard"]
                } else {
                    &["view"]
                })
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("plugin_name", "Plugin").sortable(),
            Column::text("plugin_version", "Version"),
            Column::text("source", "Source"),
            Column::badge("status", "Status").colors(STATUS_COLORS).sortable(),
            Column::badge("validation_status", "Validation").colors(super::STATE_COLORS),
            Column::text("created_at", "Added").sortable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::visit("view", "Review", format!("{PATH}/{{key}}"))
                .icon(Icon::Eye)
                .icon_only(),
            discard_action(format!("{PATH}/{{key}}/discard")).icon_only(),
        ],
        bulk_actions: Vec::new(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No plugin installs yet"),
    };
    Ok(Installs {
        actions: add_actions(),
        table,
    }
    .render())
}

fn discard_action(url: String) -> Action {
    Action::post("discard", "Discard", url)
        .icon(Icon::Trash2)
        .variant(Variant::Destructive)
        .confirm(
            "Discard plugin",
            Some("The downloaded archive is deleted and nothing is installed."),
            "Discard",
        )
}

fn name(review: &PluginInstallReview) -> String {
    review
        .plugin_name
        .clone()
        .or_else(|| review.archive_filename.clone())
        .unwrap_or_else(|| format!("#{}", review.id))
}

async fn find(user: &User, id: i64) -> laravel::Result<PluginInstallReview> {
    access(user)?;
    installs::recover_interrupted().await?;
    PluginInstallReview::query()
        .filter(PluginInstallReview::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}

/// What an admin reads before installing a plugin.
#[typescript]
#[derive(Serialize)]
pub struct PluginReview {
    plugin_id: Option<String>,
    version: Option<String>,
    /// The version it replaces.
    installed_version: Option<String>,
    api_version: Option<String>,
    status: String,
    tone: Tone,
    waiting: bool,
    /// What stops it being installed.
    problems: Vec<String>,
    permissions: Vec<PluginEntry>,
    /// The permissions the installed version doesn't have.
    new_permissions: Vec<String>,
    capabilities: Vec<String>,
    hooks: Vec<PluginEntry>,
    actions: Vec<PluginEntry>,
    endpoints: Vec<PluginEntry>,
    source: String,
    repository: Option<String>,
    release: Option<String>,
    release_url: Option<String>,
    filename: Option<String>,
    sha256: Option<String>,
    added_at: Option<String>,
}

#[derive(Page)]
#[page("plugins/Review")]
pub struct Review {
    title: String,
    description: Option<String>,
    actions: Vec<Action>,
    review: PluginReview,
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let review = find(&user, id).await?;
    let manifest = review.manifest_snapshot.clone().unwrap_or(Value::Null);
    let list = |key: &str| manifest.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let names = |key: &str| -> Vec<String> {
        list(key)
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    };
    let existing = match &review.plugin_id {
        Some(plugin_id) => installs::existing(plugin_id).await?,
        None => None,
    };
    let installed = existing.as_ref().filter(|plugin| plugin.path.is_some());
    let mut problems: Vec<String> = review
        .validation_errors
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| error.as_str().map(str::to_owned))
        .collect();
    if review.is_waiting()
        && let Some(plugin_id) = &review.plugin_id
    {
        problems.extend(installs::blocked(plugin_id, existing.as_ref()));
    }
    let permissions = names("permissions");
    let new_permissions = installed.map_or_else(Vec::new, |plugin| {
        let held = plugin.permission_names();
        permissions
            .iter()
            .filter(|name| !held.contains(name))
            .cloned()
            .collect()
    });

    let mut actions = Vec::new();
    if review.is_waiting() {
        if problems.is_empty() {
            let (title, submit) = match installed {
                Some(_) => ("Update plugin", "Update"),
                None => ("Install plugin", "Install"),
            };
            let mut enable = Field::toggle("enable", "Enable it now").help("Leave off to fill in its settings first.");
            if installed.is_some_and(|plugin| plugin.enabled) {
                enable = enable.on();
            }
            actions.push(
                Action::post("install", submit, format!("{PATH}/{}/install", review.id))
                    .icon(Icon::ShieldCheck)
                    .variant(Variant::Default)
                    .confirm(
                        title,
                        Some("Installing trusts this plugin to run with the permissions listed on this page. Only install plugins from people you trust."),
                        submit,
                    )
                    .field(enable),
            );
        }
        actions.push(discard_action(format!("{PATH}/{}/discard", review.id)));
    } else if let Some(plugin) = installed.filter(|_| review.status == "installed") {
        actions.push(Action::visit("plugin", "Open plugin", format!("{PLUGINS}/{}", plugin.id)).icon(Icon::Eye));
    }

    Ok(Review {
        title: name(&review),
        description: manifest.get("description").and_then(Value::as_str).map(str::to_owned),
        actions,
        review: PluginReview {
            version: review.plugin_version.clone(),
            installed_version: installed.and_then(|plugin| plugin.version.clone()),
            api_version: review.api_version.clone(),
            status: lang::get!(&status_label(&review.status)),
            tone: match review.status.as_str() {
                "review_ready" => Tone::Warning,
                "discarded" => Tone::Gray,
                other => tone(other),
            },
            waiting: review.is_waiting(),
            problems,
            permissions: permissions
                .into_iter()
                .map(|name| described(name, manifest::PERMISSIONS))
                .collect(),
            new_permissions,
            capabilities: names("capabilities"),
            hooks: names("hooks")
                .into_iter()
                .map(|name| described(name, manifest::HOOKS))
                .collect(),
            actions: entries(list("actions")),
            endpoints: entries(list("api_endpoints")),
            source: lang::get!(if review.source_type == "github_release" {
                "GitHub release"
            } else {
                "Uploaded archive"
            }),
            repository: review.source_origin.clone(),
            release: review.tag(),
            release_url: review.release_url(),
            filename: review.archive_filename.clone(),
            sha256: review.archive_sha256.clone(),
            added_at: review.created_at.map(|at| at.strftime("%b %-d, %Y %H:%M").to_string()),
            plugin_id: review.plugin_id,
        },
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Upload {
    #[validate(required, extensions("zip"), max_kilobytes(51_200), label = "Plugin zip")]
    archive: Option<UploadedFile>,
}

pub async fn upload(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Upload>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let Some(file) = input.archive else {
        laravel::validation::invalid!(archive => lang::get!("The :attribute field is required.", attribute = lang::get!("Plugin zip")));
    };
    let bytes = file.bytes().await?.to_vec();
    match installs::stage_upload(bytes, file.client_name(), user.id).await {
        Ok(review) => Ok(Redirect::to(format!("{PATH}/{review}"))),
        Err(error) => laravel::validation::invalid!(archive => error.to_string()),
    }
}

/// `owner/repo`, or a GitHub URL of one.
pub(super) struct Repository;

impl ValidationRule for Repository {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(value) if !value.trim().is_empty() && installs::parse_repository(value).is_none() => {
                Err(field.reject("Enter the repository as owner/repo, or its GitHub URL."))
            }
            _ => Ok(()),
        }
    }
}

#[laravel::input]
#[validate(anyone)]
pub struct FromGithub {
    #[validate(required, Repository, label = "Repository")]
    repository: String,
}

pub async fn github(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<FromGithub>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let repository = installs::parse_repository(&input.repository).or_abort(422)?;
    match installs::stage_release(&repository, None, user.id).await {
        Ok(review) => Ok(Redirect::to(format!("{PATH}/{review}"))),
        Err(error) => laravel::validation::invalid!(repository => error.to_string()),
    }
}

#[laravel::input]
#[validate(anyone)]
pub struct Approval {
    enable: Option<bool>,
}

pub async fn install(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Approval>,
) -> laravel::Result<Redirect> {
    let review = find(&user, id).await?;
    match installs::approve(&review, user.id, input.enable.unwrap_or(false)).await {
        Ok(plugin) => {
            let title = lang::get!(
                "Installed :name :version",
                name = plugin.name,
                version = plugin.version.clone().unwrap_or_default()
            );
            let next = (!plugin.enabled).then_some("Check its settings, then enable it.");
            toast("success", &title, next)?;
            Ok(Redirect::to(format!("{PLUGINS}/{}", plugin.id)))
        }
        Err(error) => {
            toast("error", "The plugin couldn't be installed", Some(&error.to_string()))?;
            Ok(Redirect::back())
        }
    }
}

pub async fn discard(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let review = find(&user, id).await?;
    installs::discard(&review, user.id).await?;
    toast("success", "Plugin discarded", None)?;
    Ok(Redirect::to(PATH))
}
