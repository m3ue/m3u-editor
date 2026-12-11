//! EPG Channels (`App\Filament\Resources\EpgChannels\EpgChannelResource`): the user's EPG
//! channels, with their editable names and icon (the `*_custom` overrides), and Find & Replace
//! and its undo, for the selected channels or an EPG's (or every EPG's).

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, toast};
use crate::jobs::FindAndReplace;
use crate::models::{Epg, EpgChannelCustom, User};
use crate::playlist::find_replace::{Options, Scope};
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

/// The columns the search box reads: the overrides (Filament's searchable text input columns)
/// and the provider names beside them (`getGloballySearchableAttributes()`).
const SEARCHABLE: &[&str] = &[
    "display_name_custom",
    "name_custom",
    "display_name",
    "name",
    "lang",
    "channel_id",
];

const SORTABLE: &[&str] = &["lang", "channel_id", "created_at", "updated_at"];

/// The columns Find & Replace edits.
const COLUMNS: [(&str, &str); 3] = [
    ("icon", "Channel Icon"),
    ("name", "Channel Name"),
    ("display_name", "Display Name"),
];

/// The EPG channels.
#[derive(Page)]
#[page("epg-channels/Index")]
pub struct Index {
    table: Table,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ChannelQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    epg: Option<String>,
}

fn owned(user: &User) -> laravel::db::Builder<EpgChannelCustom> {
    EpgChannelCustom::query().filter(EpgChannelCustom::user_id.eq(user.id))
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<ChannelQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let epgs: Vec<(i64, String)> = Epg::query()
        .filter(Epg::user_id.eq(user.id))
        .order_by(Epg::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|epg| (epg.id, epg.name))
        .collect();
    let epg_filter = TableFilter::new(
        "epg",
        "EPG",
        epgs.iter()
            .map(|(id, name)| Choice::new(&id.to_string(), name))
            .collect(),
        query.epg.clone(),
    );

    let mut records = owned(&user);
    if let Some(epg_id) = epg_filter.value.as_deref().and_then(|id| id.parse::<i64>().ok()) {
        records = records.filter(EpgChannelCustom::epg_id.eq(epg_id));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (channels, sort, pagination) = resource::paginate(records, &table_query, SEARCHABLE, SORTABLE, "id").await?;

    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let epg_name = |id: i64| {
        epgs.iter()
            .find(|(epg_id, _)| *epg_id == id)
            .map(|(_, name)| name.clone())
    };
    let rows = channels
        .into_iter()
        .map(|channel| {
            let mut row = Row::new(channel.id.to_string())
                .cell("logo", channel.icon_custom.clone().or(channel.icon.clone()))
                .cell("display_name_custom", channel.display_name_custom.clone())
                .cell("name_custom", channel.name_custom.clone())
                .cell("lang", channel.lang.clone())
                .cell("channel_id", channel.channel_id.clone())
                .cell("epg", epg_name(channel.epg_id))
                .cell("created_at", formatted(channel.created_at))
                .cell("updated_at", formatted(channel.updated_at))
                .placeholder("name_custom", channel.name.clone())
                .value("icon_custom", channel.icon_custom.clone())
                .value("display_name_custom", channel.display_name_custom.clone())
                .value("name_custom", channel.name_custom.clone())
                .actions(&["edit"]);
            if let Some(display_name) = &channel.display_name {
                row = row.placeholder("display_name_custom", display_name.clone());
            }
            row
        })
        .collect();

    let epg_choices: Vec<(String, String)> = epgs.iter().map(|(id, name)| (id.to_string(), name.clone())).collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::image("logo", "Logo").toggleable(),
            Column::text_input("display_name_custom", "Display Name", "/epg-channels/{key}/cells").toggleable(),
            Column::text_input("name_custom", "Name", "/epg-channels/{key}/cells").toggleable(),
            Column::text("lang", "Lang").sortable().toggleable(),
            Column::text("channel_id", "Channel id").sortable().toggleable(),
            Column::text("epg", "Epg").toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
            Column::text("updated_at", "Updated at").sortable().hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![Action::group(
            "find_replace",
            "Find & Replace",
            vec![
                find_replace_fields(
                    scope_fields(
                        Action::post("find-replace", "Find & Replace", "/epg-channels/find-replace")
                            .icon(Icon::Search)
                            .confirm(
                                "Find & Replace",
                                Some("Select what you would like to find and replace in your channels list."),
                                "Replace now",
                            ),
                        &epg_choices,
                    ),
                    "Column to modify",
                ),
                scope_fields(
                    Action::post("find-replace-reset", "Undo Find & Replace", "/epg-channels/find-replace-reset")
                        .icon(Icon::Undo2)
                        .confirm(
                            "Undo Find & Replace",
                            Some(
                                "Reset Find & Replace results back to EPG defaults. This will remove any custom values set in the selected column.",
                            ),
                            "Reset now",
                        ),
                    &epg_choices,
                )
                .field(column_field("Column to reset")),
            ],
        )],
        row_actions: vec![
            Action::put("edit", "Edit", "/epg-channels/{key}")
                .icon(Icon::Pencil)
                .icon_only()
                .confirm("Edit EPG Channel", None, "Save changes")
                .field(
                    Field::text("icon_custom", "Icon")
                        .help("Leave empty to use provider icon."),
                )
                .field(
                    Field::text("display_name_custom", "Display Name")
                        .help("Leave empty to use provider display name."),
                )
                .field(Field::text("name_custom", "Name").help("Leave empty to use provider name.")),
        ],
        bulk_actions: vec![
            find_replace_fields(
                Action::post("find-replace", "Find & Replace", "/epg-channels/find-replace")
                    .icon(Icon::Search)
                    .confirm(
                        "Find & Replace",
                        Some("Select what you would like to find and replace in the selected epg channels."),
                        "Replace now",
                    ),
                "Column to modify",
            ),
            Action::post("find-replace-reset", "Undo Find & Replace", "/epg-channels/find-replace-reset")
                .icon(Icon::Undo2)
                .confirm(
                    "Undo Find & Replace",
                    Some(
                        "Reset Find & Replace results back to epg defaults for the selected epg channels. This will remove any custom values set in the selected column.",
                    ),
                    "Reset now",
                )
                .field(column_field("Column to reset")),
        ],
        record_action: None,
        poll: None,
        filters: vec![epg_filter],
        empty: "No EPG channels".to_owned(),
    };
    Ok(Index { table }.render())
}

/// The header actions' "All EPGs" switch, and the EPG when it's off.
fn scope_fields(action: Action, epgs: &[(String, String)]) -> Action {
    action
        .field(
            Field::toggle("all_epgs", "All EPGs")
                .on()
                .help("Apply find and replace to all EPGs? If disabled, it will only apply to the selected EPG."),
        )
        .field(
            Field::select("epg", "EPG", epgs.to_vec())
                .required()
                .visible_when_equals("all_epgs", false)
                .help("Select the EPG you would like to apply changes to."),
        )
}

fn column_field(label: &str) -> Field {
    Field::select(
        "column",
        label,
        COLUMNS
            .iter()
            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
    )
    .required()
    .default("icon")
}

/// Find & Replace's switch, column, pattern and replacement.
fn find_replace_fields(action: Action, column_label: &str) -> Action {
    action
        .field(
            Field::toggle("use_regex", "Use Regex")
                .on()
                .help("Use regex patterns to find and replace. If disabled, will use direct string comparison."),
        )
        .field(column_field(column_label))
        .field(
            Field::text("find_replace", "Pattern to replace")
                .required()
                .label_when("use_regex", false, "String to replace")
                .placeholder("^(US- |UK- |CA- )")
                .placeholder_when("use_regex", false, "US -")
                .help_when_all(
                    &[("use_regex", json!(false))],
                    "This is the string you want to find and replace.",
                )
                .help("This is the regex pattern you want to find. Make sure to use valid regex syntax."),
        )
        .field(Field::text("replace_with", "Replace with (optional)").placeholder("Leave empty to remove"))
}

#[laravel::input]
#[validate(anyone)]
pub struct FindReplaceForm {
    /// A bulk action's channels; a header action has none.
    #[serde(default)]
    keys: Vec<String>,
    all_epgs: Option<bool>,
    epg: Option<String>,
    #[serde(default)]
    use_regex: bool,
    #[validate(required, one_of("icon", "name", "display_name"), label = "Column to modify")]
    column: String,
    find_replace: Option<String>,
    replace_with: Option<String>,
}

impl FindReplaceForm {
    /// `channels` (the user's selected ones) or the EPG (`all_epgs` off), and always the user.
    async fn scope(&self, user: &User) -> laravel::Result<Scope> {
        let mut scope = Scope {
            user_id: Some(user.id),
            ..Scope::default()
        };
        if !self.keys.is_empty() {
            let ids: Vec<i64> = self.keys.iter().filter_map(|key| key.parse().ok()).collect();
            scope.ids = Some(
                owned(user)
                    .filter(EpgChannelCustom::id.is_in(ids))
                    .pluck(EpgChannelCustom::id)
                    .await?,
            );
        } else if self.all_epgs == Some(false) {
            let Some(epg_id) = self.epg.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
                laravel::validation::invalid!(epg => lang::trans(
                    "The :attribute field is required.",
                    &[("attribute", &lang::trans("EPG", &[]))],
                ));
            };
            let epg = Epg::query()
                .filter(Epg::id.eq(epg_id) & Epg::user_id.eq(user.id))
                .first()
                .await?
                .or_abort(404)?;
            scope.epg_id = Some(epg.id);
        }
        Ok(scope)
    }
}

/// Queues the Rust run of `EpgChannelFindAndReplace` (or its reset), which notifies the user.
async fn queue(user: &User, job: &str, options: Options) -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone_name();
    FindAndReplace {
        options,
        timezone: Some(timezone),
        context: json!({ "job": job, "user_id": user.id, "notify": true, "chain": null }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Find & Replace".
pub async fn find_replace(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    let Some(find) = input.find_replace.clone().filter(|find| !find.is_empty()) else {
        laravel::validation::invalid!(find_replace => lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::trans(if input.use_regex { "Pattern to replace" } else { "String to replace" }, &[]))],
        ));
    };
    let scope = input.scope(&user).await?;
    queue(
        &user,
        "EpgChannelFindAndReplace",
        Options {
            target: "epg_channels".to_owned(),
            reset: false,
            column: Some(input.column.clone()),
            use_regex: input.use_regex,
            find_replace: find,
            replace_with: input.replace_with.clone().unwrap_or_default(),
            scope,
        },
    )
    .await?;
    toast(
        "success",
        "Find & Replace started",
        Some(&lang::get(
            "Find & Replace working in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// "Undo Find & Replace".
pub async fn find_replace_reset(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    let scope = input.scope(&user).await?;
    queue(
        &user,
        "EpgChannelFindAndReplaceReset",
        Options {
            target: "epg_channels".to_owned(),
            reset: true,
            column: Some(input.column.clone()),
            use_regex: false,
            find_replace: String::new(),
            replace_with: String::new(),
            scope,
        },
    )
    .await?;
    toast(
        "success",
        "Find & Replace reset started",
        Some(&lang::get(
            "Find & Replace reset working in the background. You will be notified once the process is complete.",
        )),
    )?;
    Ok(Redirect::back())
}

/// The edit form: the overrides (blank for the provider's value).
#[laravel::input]
#[validate(anyone)]
pub struct ChannelForm {
    #[validate(max_length(255), label = "Icon")]
    icon_custom: Option<String>,
    #[validate(max_length(255), label = "Display Name")]
    display_name_custom: Option<String>,
    #[validate(max_length(255), label = "Name")]
    name_custom: Option<String>,
}

fn blank_to_none(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// "Edit".
pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChannelForm>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    let after = [
        (
            "icon_custom",
            channel.icon_custom.clone(),
            blank_to_none(input.icon_custom),
        ),
        (
            "display_name_custom",
            channel.display_name_custom.clone(),
            blank_to_none(input.display_name_custom),
        ),
        (
            "name_custom",
            channel.name_custom.clone(),
            blank_to_none(input.name_custom),
        ),
    ];
    save(&channel, &after).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// The name cells (Filament's `TextInputColumn`s): each saves only its own column.
#[laravel::input]
#[validate(anyone)]
pub struct Cells {
    #[validate(max_length(255), label = "Display Name")]
    display_name_custom: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Name")]
    name_custom: Sometimes<Option<String>>,
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    let channel = find(&user, id).await?;
    let mut after = Vec::new();
    if let Sometimes::Present(value) = input.display_name_custom {
        after.push((
            "display_name_custom",
            channel.display_name_custom.clone(),
            blank_to_none(value),
        ));
    }
    if let Sometimes::Present(value) = input.name_custom {
        after.push(("name_custom", channel.name_custom.clone(), blank_to_none(value)));
    }
    save(&channel, &after).await?;
    Ok(Redirect::back())
}

/// The changed overrides, with `updated_at` when any changes.
async fn save(channel: &EpgChannelCustom, columns: &[(&str, Option<String>, Option<String>)]) -> laravel::Result<()> {
    let mut values = db::Values::new();
    let mut dirty = false;
    for (column, before, after) in columns {
        if before != after {
            values = values.set(*column, after.clone());
            dirty = true;
        }
    }
    if dirty {
        EpgChannelCustom::query()
            .filter(col("id").eq(channel.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(())
}

/// A channel's overrides and the provider values behind them, for the guide viewer's edit
/// dialog (`ChannelValues` in `components/epg-viewer.tsx`).
#[derive(serde::Serialize)]
pub struct ChannelValues {
    icon_custom: Option<String>,
    display_name_custom: Option<String>,
    name_custom: Option<String>,
    icon: Option<String>,
    display_name: Option<String>,
    name: String,
}

pub async fn values(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Json<ChannelValues>> {
    let channel = find(&user, id).await?;
    Ok(Json(ChannelValues {
        icon_custom: channel.icon_custom,
        display_name_custom: channel.display_name_custom,
        name_custom: channel.name_custom,
        icon: channel.icon,
        display_name: channel.display_name,
        name: channel.name,
    }))
}

async fn find(user: &User, id: i64) -> laravel::Result<EpgChannelCustom> {
    owned(user)
        .filter(EpgChannelCustom::id.eq(id))
        .first()
        .await?
        .or_abort(404)
}
