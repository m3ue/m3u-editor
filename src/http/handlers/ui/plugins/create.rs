//! Create Plugin (`CreatePlugin`): a wizard whose answers make a new plugin's starter files
//! (`crate::plugins::scaffold`), shown to read and downloaded as a zip.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::http::Download;
use laravel::prelude::*;
use laravel::validation::{Field as InputField, RuleError, ValidationRule};
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::json;

use super::access;
use super::installs::Repository;
use crate::http::handlers::ui::resource::rules::Cron;
use crate::http::handlers::ui::resource::{Field, Form, FormSection, FormTab, Method};
use crate::models::User;
use crate::plugins::scaffold::{self, Blueprint};
use crate::plugins::{installs, manifest};
use crate::support::strings;
use laravel::lang;

pub(super) const PATH: &str = "/create-plugin";

/// Where the session keeps the last blueprint, for its page and download.
const SESSION_KEY: &str = "plugin_blueprint";

#[derive(Page)]
#[page("plugins/Create")]
pub struct Create {
    form: Form,
}

fn choices<'a>(
    pairs: impl IntoIterator<Item = &'a (&'static str, &'static str)>,
) -> Vec<(String, String, Option<String>)> {
    pairs
        .into_iter()
        .map(|(name, description)| ((*name).to_owned(), (*name).to_owned(), Some(lang::get!(description))))
        .collect()
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let tabs = vec![
        FormTab::new(
            "details",
            "Details",
            vec![
                FormSection::new(
                    None,
                    vec![
                        Field::text("name", "Name"),
                        Field::text("plugin_id", "Plugin ID")
                            .placeholder("my-plugin")
                            .help("Names its folder and files, and can't change later. Made from the name when left empty."),
                        Field::textarea("description", "Description").column_span_full(),
                        Field::text("repository", "GitHub Repository")
                            .placeholder("owner/repo")
                            .help("Where you'll publish it, so M3U Editor can check for updates.")
                            .column_span_full(),
                    ],
                )
                .columns(2),
            ],
        ),
        FormTab::new(
            "behavior",
            "What it does",
            vec![
                FormSection::new(
                    None,
                    vec![
                        Field::checkboxes("capabilities", "Capabilities", choices(scaffold::CAPABILITIES)),
                        Field::checkboxes("hooks", "Hooks", choices(manifest::HOOKS))
                            .help("The plugin runs each time one of these happens."),
                    ],
                ),
                FormSection::new(
                    Some("Schedule"),
                    vec![
                        Field::toggle("scheduled", "Run on a schedule")
                            .help("Adds an action with settings to turn its schedule on and change it."),
                        Field::cron("schedule", "Schedule").visible_when("scheduled"),
                    ],
                ),
            ],
        ),
        FormTab::new(
            "access",
            "Permissions",
            vec![FormSection::new(
                None,
                vec![
                    Field::checkboxes("permissions", "Permissions", choices(scaffold::permissions())).help(
                        "Pick only what it needs: admins see these before they install it. The ones its hooks and schedule need are added for you.",
                    ),
                ],
            )],
        ),
        FormTab::new(
            "files",
            "Starter files",
            vec![FormSection::new(
                None,
                vec![
                    Field::toggle("release_workflow", "GitHub release workflow")
                        .help("Publishes a release M3U Editor can install when you push a version tag."),
                    Field::toggle("ai_notes", "Notes for AI coding tools")
                        .help("An AGENTS.md with the plugin API's rules and the calls this plugin may make."),
                ],
            )],
        ),
    ];
    let values = BTreeMap::from([
        ("capabilities".to_owned(), json!([])),
        ("hooks".to_owned(), json!([])),
        ("permissions".to_owned(), json!(["db_read"])),
        ("scheduled".to_owned(), json!(false)),
        ("schedule".to_owned(), json!("0 3 * * *")),
        ("release_workflow".to_owned(), json!(true)),
        ("ai_notes".to_owned(), json!(true)),
    ]);
    Ok(Create {
        form: Form {
            url: PATH.to_owned(),
            method: Method::Post,
            tabs,
            values,
            submit_label: "Create Plugin".to_owned(),
        }
        .rules_from::<NewPlugin>(),
    }
    .render())
}

struct PluginId;

impl ValidationRule for PluginId {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(id) if !id.is_empty() && !manifest::valid_id(id) => {
                Err(field.reject("The :attribute may only have lowercase letters, numbers, dashes and underscores."))
            }
            _ => Ok(()),
        }
    }
}

/// A name an id can be made from, for a plugin without one of its own.
struct Sluggable;

impl ValidationRule for Sluggable {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(name) if plugin_id(name).is_empty() => {
                Err(field.reject("The :attribute needs at least one letter or number."))
            }
            _ => Ok(()),
        }
    }
}

fn plugin_id(name: &str) -> String {
    let slug = strings::slug(name);
    slug.get(..64).unwrap_or(&slug).trim_matches('-').to_owned()
}

#[laravel::input]
#[validate(anyone)]
pub struct NewPlugin {
    #[validate(required, max_length(100), Sluggable, label = "Name")]
    name: String,
    #[validate(PluginId, label = "Plugin ID")]
    plugin_id: Option<String>,
    #[validate(max_length(500), label = "Description")]
    description: Option<String>,
    #[validate(Repository, label = "GitHub Repository")]
    repository: Option<String>,
    capabilities: Option<Vec<String>>,
    hooks: Option<Vec<String>>,
    scheduled: Option<bool>,
    #[validate(Cron, label = "Schedule")]
    schedule: Option<String>,
    permissions: Option<Vec<String>>,
    release_workflow: Option<bool>,
    ai_notes: Option<bool>,
}

/// The picks that are on offer, in the offer's order.
fn offered<'a>(
    picked: Option<Vec<String>>,
    offers: impl IntoIterator<Item = &'a (&'static str, &'static str)>,
) -> Vec<String> {
    let picked = picked.unwrap_or_default();
    offers
        .into_iter()
        .filter(|(name, _)| picked.iter().any(|pick| pick == name))
        .map(|(name, _)| (*name).to_owned())
        .collect()
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Valid(input): Valid<NewPlugin>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let filled = |text: Option<String>| text.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty());
    let name = input.name.trim().to_owned();
    let blueprint = Blueprint {
        id: filled(input.plugin_id).unwrap_or_else(|| plugin_id(&name)),
        name,
        description: filled(input.description).unwrap_or_default(),
        repository: input.repository.as_deref().and_then(installs::parse_repository),
        capabilities: offered(input.capabilities, scaffold::CAPABILITIES),
        hooks: offered(input.hooks, manifest::HOOKS),
        permissions: offered(input.permissions, scaffold::permissions()),
        schedule: input
            .scheduled
            .unwrap_or(false)
            .then(|| filled(input.schedule).unwrap_or_else(|| "0 3 * * *".to_owned())),
        release_workflow: input.release_workflow.unwrap_or(false),
        ai_notes: input.ai_notes.unwrap_or(false),
    };
    session.put(SESSION_KEY, &blueprint);
    Ok(Redirect::to(format!("{PATH}/ready")))
}

/// One of the new plugin's files.
#[typescript]
#[derive(Serialize)]
pub struct PluginFile {
    path: String,
    contents: String,
}

#[derive(Page)]
#[page("plugins/Created")]
pub struct Created {
    title: String,
    download_url: String,
    filename: String,
    files: Vec<PluginFile>,
}

fn drafted(session: &Session) -> Option<Blueprint> {
    session.get::<Blueprint>(SESSION_KEY)
}

/// The new plugin's files, to read and download.
pub async fn ready(Authenticated(user): Authenticated<User>, session: Session) -> laravel::Result<Response> {
    access(&user)?;
    let Some(blueprint) = drafted(&session) else {
        return Ok(Redirect::to(PATH).into_response());
    };
    Ok(Created {
        title: blueprint.name.clone(),
        download_url: format!("{PATH}/download"),
        filename: format!("{}.zip", blueprint.id),
        files: blueprint
            .files()
            .into_iter()
            .map(|(path, contents)| PluginFile { path, contents })
            .collect(),
    }
    .render()
    .into_response())
}

pub async fn download(Authenticated(user): Authenticated<User>, session: Session) -> laravel::Result<Response> {
    access(&user)?;
    let Some(blueprint) = drafted(&session) else {
        return Ok(Redirect::to(PATH).into_response());
    };
    Ok(Download::new(format!("{}.zip", blueprint.id), blueprint.zip()?).into_response())
}
