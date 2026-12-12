//! A custom playlist's create and edit pages (`CreateAction` and `EditCustomPlaylist`): the form
//! the merged playlists share (`combined::form`) with the Processing tab of its own, and on edit
//! its groups and categories below it.

use std::collections::{BTreeMap, BTreeSet};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::super::combined::{self, CombinedPlaylist, Kind};
use super::KIND;
use super::tags::{self, TagKind};
use crate::custom_playlist::duplicate::tags_of;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Field, Form, FormSection, FormTab, Icon, Table, TableQuery, TableTab, toast,
};
use crate::models::User;
use crate::support::lang;

/// The create and edit page.
#[derive(Page)]
#[page("custom-playlists/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// The groups and categories (none while creating).
    table: Option<Table>,
}

/// The edit page's table: its tab and its search, sort and page.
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

impl EditQuery {
    fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// The Processing tab: configs that run after each sync (`processing_config`).
async fn processing(playlist: &CombinedPlaylist) -> laravel::Result<(Vec<FormTab>, Vec<(String, Value)>)> {
    // `groupTags()->pluck('name', 'name')->sort()`: each name once, sorted
    let mut groups = vec![Choice::new("all", "All groups")];
    if playlist.id != 0 {
        let names: BTreeSet<String> = tags_of(playlist.id, &playlist.uuid)
            .await?
            .into_iter()
            .filter_map(|(_, name, _)| name)
            .collect();
        groups.extend(names.iter().map(|name| Choice::new(name, name)));
    }
    let pairs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
            .collect()
    };
    let repeater = Field::repeater(
        "processing_config",
        "",
        vec![
            Field::toggle("enabled", "Enabled").on(),
            Field::select(
                "action",
                "Action",
                pairs(&[("sort_alpha", "Sort Alpha"), ("recount", "Renumber Channels")]),
            )
            .required(),
            Field::select(
                "type",
                "Target",
                pairs(&[
                    ("all", "All Channels"),
                    ("live", "Live Channels"),
                    ("vod", "VOD Channels"),
                ]),
            )
            .required(),
            Field::multi_select("groups", "Groups", groups).column_span(2),
            Field::select(
                "column",
                "Sort By",
                pairs(&[
                    ("title", "Title (or override if set)"),
                    ("name", "Name (or override if set)"),
                    ("stream_id", "ID (or override if set)"),
                    ("channel", "Channel No."),
                ]),
            )
            .required()
            .visible_when_equals("action", "sort_alpha")
            .column_span(2),
            Field::select(
                "sort",
                "Sort Order",
                pairs(&[("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]),
            )
            .required()
            .visible_when_equals("action", "sort_alpha")
            .column_span(2),
            Field::number("start", "Start Number", Some(0), None)
                .required()
                .visible_when_equals("action", "recount")
                .column_span_full(),
        ],
        4,
    )
    .repeater_items(
        "Add processing config",
        &["action", "type", "groups"],
        "New config",
        BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("action".to_owned(), json!("sort_alpha")),
            ("type".to_owned(), json!("all")),
            ("groups".to_owned(), json!(["all"])),
            ("column".to_owned(), json!("title")),
            ("sort".to_owned(), json!("ASC")),
            ("start".to_owned(), json!(1)),
        ]),
    )
    .item_label_joined()
    .reorderable()
    .disabled_by("enabled")
    .column_span_full();
    let tab = FormTab::new(
        "processing",
        "Processing",
        vec![
            FormSection::new(Some("Processing Configs"), vec![repeater]).description(
                "Define processing configs that automatically run after each sync. Configs execute in order.",
            ),
        ],
    )
    .icon(Icon::RefreshCw);
    let stored = if playlist.id == 0 {
        None
    } else {
        db::table(KIND.table())
            .filter(col("id").eq(playlist.id))
            .value::<Option<Value>>("processing_config")
            .await?
            .flatten()
    };
    let items = crate::playlist::output::items(stored.as_ref());
    Ok((vec![tab], vec![("processing_config".to_owned(), json!(items))]))
}

/// A processing config.
#[laravel::input]
pub struct ProcessingConfig {
    enabled: Option<bool>,
    #[validate(required, one_of("sort_alpha", "recount"), label = "Action")]
    action: Option<String>,
    #[validate(required, one_of("all", "live", "vod"), label = "Target")]
    r#type: Option<String>,
    groups: Option<Vec<String>>,
    #[validate(one_of("title", "name", "stream_id", "channel"), label = "Sort By")]
    column: Option<String>,
    #[validate(one_of("ASC", "DESC"), label = "Sort Order")]
    sort: Option<String>,
    #[validate(min_value(0), label = "Start Number")]
    start: Option<i64>,
}

#[laravel::input]
#[validate(anyone)]
pub struct ProcessingForm {
    processing_config: Sometimes<Vec<ProcessingConfig>>,
}

/// The configs as stored: a hidden field isn't saved (Filament doesn't dehydrate it), so each
/// keeps only its action's keys.
fn stored_configs(configs: &[ProcessingConfig]) -> Value {
    Value::Array(
        configs
            .iter()
            .map(|config| {
                let mut stored = json!({
                    "enabled": config.enabled.unwrap_or(true),
                    "action": config.action,
                    "type": config.r#type,
                    "groups": config.groups.clone().unwrap_or_default(),
                });
                match config.action.as_deref() {
                    Some("sort_alpha") => {
                        stored["column"] = json!(config.column.as_deref().unwrap_or("title"));
                        stored["sort"] = json!(config.sort.as_deref().unwrap_or("ASC"));
                    }
                    Some("recount") => stored["start"] = json!(config.start.unwrap_or(1)),
                    _ => {}
                }
                stored
            })
            .collect(),
    )
}

/// Saves the Processing tab, when it was sent.
async fn save_processing(id: i64, input: ProcessingForm) -> laravel::Result<()> {
    if let Sometimes::Present(configs) = input.processing_config {
        db::table(KIND.table())
            .filter(col("id").eq(id))
            .update(Values::new().set("processing_config", stored_configs(&configs)))
            .await?;
    }
    Ok(())
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::blank(&user);
    Ok(Edit {
        title: lang::trans("New custom playlist", &[]),
        actions: Vec::new(),
        form: combined::form(KIND, &playlist, &user, (Vec::new(), Vec::new())).await?,
        table: None,
    }
    .render())
}

/// Create it, then on to its edit page (`successRedirectUrl()`).
pub async fn store(Authenticated(user): Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let blank = combined::blank(&user);
    let prepared = combined::prepare(KIND, &user, &blank, &request).await?;
    let id = combined::create(KIND, &prepared.after, fresh_timestamp().await?).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{}/{id}/edit", KIND.path())))
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<EditQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::find(KIND, &user, id).await?;
    let kind = query
        .active_tab
        .as_deref()
        .and_then(TagKind::parse)
        .unwrap_or(TagKind::Groups);
    let tabs = vec![
        TableTab::new(
            "groups",
            "Groups",
            None,
            Some(tags::count(&playlist, TagKind::Groups).await?),
        ),
        TableTab::new(
            "categories",
            "Categories",
            None,
            Some(tags::count(&playlist, TagKind::Categories).await?),
        ),
    ];
    Ok(Edit {
        title: playlist.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("{}/{id}?to=index", KIND.path()))
                .icon(Icon::Trash2)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        form: combined::form(KIND, &playlist, &user, processing(&playlist).await?).await?,
        table: Some(tags::table(&playlist, kind, &query.table(), tabs).await?),
    }
    .render())
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let before = combined::find(KIND, &user, id).await?;
    let combined::Prepared {
        after,
        assigned_auth_ids,
        tabs,
    } = combined::prepare(KIND, &user, &before, &request).await?;
    let processing: ProcessingForm = request.validate().await?;
    let now = fresh_timestamp().await?;
    combined::assign_auths(KIND, &before, assigned_auth_ids, now).await?;
    let root = crate::http::base_url::root_url(&request);
    combined::save(KIND, &before, &after, &root, now).await?;
    save_processing(id, processing).await?;
    // `afterSave()`'s DVR and request settings
    tabs.save(Kind::Custom.owner(id), before.user_id, &user, now).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}
