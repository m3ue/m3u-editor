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
use crate::http::handlers::ui::content::channels::{self, ChannelQuery};
use crate::http::handlers::ui::content::custom_playlist::{CustomScope, Members};
use crate::http::handlers::ui::content::series::{self, SeriesQuery};
use crate::http::handlers::ui::content::vods::{self, VodQuery};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Form, FormSection, FormTab, Icon, Table, TableTab, toast,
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
    /// Where the table's drag sort posts, for its tab.
    reorder: Option<String>,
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
            ),
            Field::select(
                "type",
                "Target",
                pairs(&[
                    ("all", "All Channels"),
                    ("live", "Live Channels"),
                    ("vod", "VOD Channels"),
                ]),
            ),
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
            .visible_when_equals("action", "sort_alpha")
            .column_span(2),
            Field::select(
                "sort",
                "Sort Order",
                pairs(&[("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]),
            )
            .visible_when_equals("action", "sort_alpha")
            .column_span(2),
            Field::number("start", "Start Number", Some(0), None)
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
    #[validate(required, one_of(["sort_alpha", "recount"]), label = "Action")]
    action: Option<String>,
    #[validate(required, one_of(["all", "live", "vod"]), label = "Target")]
    r#type: Option<String>,
    groups: Option<Vec<String>>,
    #[validate(
        required_if(action, "sort_alpha").message("The :attribute field is required."),
        one_of(["title", "name", "stream_id", "channel"]),
        label = "Sort By"
    )]
    column: Option<String>,
    #[validate(required_if(action, "sort_alpha").message("The :attribute field is required."), one_of(["ASC", "DESC"]), label = "Sort Order")]
    sort: Option<String>,
    #[validate(required_if(action, "recount").message("The :attribute field is required."), min_value(0), label = "Start Number")]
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
        reorder: None,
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

/// The playlist's channels of a kind (`$ownerRecord->channels()->where('is_vod', ...)`).
async fn channel_count(playlist_id: i64, vod: bool) -> laravel::Result<i64> {
    Ok(db::table("channel_custom_playlist")
        .join(
            "channels",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        )
        .filter(col("channel_custom_playlist.custom_playlist_id").eq(playlist_id) & col("channels.is_vod").eq(vod))
        .count()
        .await? as i64)
}

/// The relation managers below the form, each a tab of the table: Live Channels, VOD Channels,
/// Series, Groups and Categories.
async fn relation_table(
    user: &User,
    playlist: &CombinedPlaylist,
    (live, vod, shows): (&ChannelQuery, &VodQuery, &SeriesQuery),
    root: &str,
) -> laravel::Result<Table> {
    let tabs = vec![
        TableTab::new(
            "live",
            &lang::trans("Live Channels", &[]),
            Some(Icon::Film),
            Some(channel_count(playlist.id, false).await?),
        ),
        TableTab::new(
            "vod",
            &lang::trans("VOD Channels", &[]),
            Some(Icon::Film),
            Some(channel_count(playlist.id, true).await?),
        ),
        TableTab::new(
            "series",
            &lang::trans("Series", &[]),
            Some(Icon::Video),
            Some(
                db::table("series_custom_playlist")
                    .filter(col("custom_playlist_id").eq(playlist.id))
                    .count()
                    .await? as i64,
            ),
        ),
        TableTab::new(
            "groups",
            &lang::trans("Groups", &[]),
            None,
            Some(tags::count(playlist, TagKind::Groups).await?),
        ),
        TableTab::new(
            "categories",
            &lang::trans("Categories", &[]),
            None,
            Some(tags::count(playlist, TagKind::Categories).await?),
        ),
    ];
    let active = live
        .active_tab()
        .filter(|tab| tabs.iter().any(|offered| offered.name == *tab))
        .unwrap_or("live")
        .to_owned();
    let scope = |members| CustomScope {
        id: playlist.id,
        uuid: playlist.uuid.clone(),
        members,
    };
    let mut table = match (active.as_str(), TagKind::parse(&active)) {
        (_, Some(kind)) => tags::table(playlist, kind, &live.table()).await?,
        ("vod", None) => vods::custom_playlist_table(user, &scope(Members::Vod), vod, root).await?,
        ("series", None) => series::custom_playlist_table(user, &scope(Members::Series), shows, root).await?,
        _ => channels::custom_playlist_table(user, &scope(Members::Live), live, root).await?,
    };
    table.tabs = tabs;
    table.active_tab = Some(active);
    Ok(table)
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(live): Query<ChannelQuery>,
    Query(vod): Query<VodQuery>,
    Query(shows): Query<SeriesQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::find(KIND, &user, id).await?;
    let root = crate::http::base_url::root_url(&request);
    let table = relation_table(&user, &playlist, (&live, &vod, &shows), &root).await?;
    // The items' tabs sort their pivot, the groups' and categories' their tags
    let reorder = table.active_tab.as_deref().map(|tab| match tab {
        "groups" | "categories" => format!("{}/{id}/tags/{tab}/reorder", KIND.path()),
        items => format!("{}/{id}/items/{items}/reorder", KIND.path()),
    });
    Ok(Edit {
        title: playlist.name.clone(),
        actions: vec![
            Action::visit("view", "View Playlist", format!("{}/{id}", KIND.path())).icon(Icon::Eye),
            Action::delete("delete", "Delete", format!("{}/{id}?to=index", KIND.path()))
                .icon(Icon::Trash2)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        form: combined::form(KIND, &playlist, &user, processing(&playlist).await?)
            .await?
            .rules_from::<ProcessingForm>(),
        table: Some(table),
        reorder,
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
