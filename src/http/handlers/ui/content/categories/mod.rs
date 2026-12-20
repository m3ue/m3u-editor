//! Categories (`CategoryResource`): a playlist's series categories, one tab per playlist, with
//! their editable names and sort orders, the Auto Enable switch, and the actions on their
//! series (`actions`), Find & Replace, and new merged categories; the edit page is in `form`.

pub(super) mod actions;
pub(super) mod form;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;

use super::find_replace::{self, FindReplaceForm};
use crate::http::handlers::ui::resource::list::{self, Reorder, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Variant, toast,
};
use crate::models::{Category, Playlist, User};
use crate::playlist::categories as category_actions;
use crate::playlist::find_replace::{Options, Scope};
use crate::playlist::groups::decimal;
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

const PATH: &str = "/categories";

const SORTABLE: &[&str] = &[
    "sort_order",
    "enabled",
    "name_internal",
    "is_merged",
    "created_at",
    "updated_at",
];

#[derive(Page)]
#[page("categories/Index")]
pub struct Index {
    subheading: String,
    table: Table,
    /// Where the table's drag sort posts.
    reorder: String,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct CategoryQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    is_merged: Option<String>,
}

impl CategoryQuery {
    fn table(&self) -> TableQuery {
        TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }
}

/// The categories.
pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<CategoryQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let table = table(&user, &query).await?;
    Ok(Index {
        subheading: lang::get(
            "Manage series categories. Only enabled series will be automatically updated on Source sync, this includes fetching episodes and metadata. You can also manually sync series to update episodes and metadata.",
        ),
        table,
        reorder: format!("{PATH}/reorder"),
    }
    .render())
}

/// The user's categories (`getTableQuery()`).
fn owned(user: &User) -> db::Builder<Category> {
    Category::query().filter(Category::user_id.eq(user.id))
}

/// The user's playlists, by name (the tabs, and the forms' playlist selects).
async fn playlists(user: &User) -> laravel::Result<Vec<Playlist>> {
    Playlist::query()
        .filter(Playlist::user_id.eq(user.id))
        .order_by(Playlist::name.asc())
        .get()
        .await
}

/// The table (`table()`), on its playlist's tab (`setupTabs()`).
async fn table(user: &User, query: &CategoryQuery) -> laravel::Result<Table> {
    let playlists = playlists(user).await?;
    let mut tabs = Vec::with_capacity(playlists.len());
    for playlist in &playlists {
        // `$playlist->categories()->count()`
        let count = Category::query()
            .filter(Category::playlist_id.eq(playlist.id))
            .count()
            .await? as i64;
        tabs.push(TableTab::new(
            &playlist.id.to_string(),
            &playlist.name,
            None,
            Some(count),
        ));
    }
    let active_tab = query
        .active_tab
        .clone()
        .filter(|tab| tabs.iter().any(|offered| &offered.name == tab))
        .or_else(|| tabs.first().map(|tab| tab.name.clone()));

    let merged_filter = TableFilter::new(
        "is_merged",
        "Merged categories",
        vec![
            Choice::new("1", "Merged categories only"),
            Choice::new("0", "Exclude merged categories"),
        ],
        query.is_merged.clone(),
    );

    let mut records = owned(user)
        .with((Category::playlist, Category::parent))
        .with_count((
            Category::series,
            Category::enabled_series,
            Category::children,
            Category::descendant_series,
            Category::enabled_descendant_series,
        ))
        .order_by(Category::sort_order.asc());
    if let Some(playlist_id) = active_tab.as_deref().and_then(|tab| tab.parse::<i64>().ok()) {
        records = records.filter(Category::playlist_id.eq(playlist_id));
    }
    match merged_filter.value.as_deref() {
        Some("1") => records = records.filter(Category::is_merged.eq(true)),
        Some("0") => records = records.filter(Category::is_merged.eq(false)),
        _ => {}
    }
    let mut page_query = query.table();
    if let Some(search) = page_query.search() {
        // The names, or the parent's (`parent.name`)
        let parents: Vec<i64> = owned(user)
            .filter(col("name").contains(search))
            .pluck(Category::id)
            .await?;
        records = records.filter(db::any([
            col("name").contains(search),
            col("name_internal").contains(search),
            Category::parent_id.is_in(parents),
        ]));
        page_query.search = None;
    }
    // The name sorts by its default name, then itself; the counts by their relationships
    let sortable = [SORTABLE, &["name", "series_count", "children_count"]].concat();
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref().filter(|sort| !SORTABLE.contains(&sort.column.as_str())) {
        let asc = sort.direction == resource::Direction::Asc;
        records = records.unordered();
        records = match sort.column.as_str() {
            "name" => records
                .order_by(if asc {
                    Category::name_internal.asc()
                } else {
                    Category::name_internal.desc()
                })
                .order_by(if asc {
                    Category::name.asc()
                } else {
                    Category::name.desc()
                }),
            "children_count" => records.order_by(if asc {
                Category::children.count().asc()
            } else {
                Category::children.count().desc()
            }),
            _ => records.order_by(if asc {
                Category::series.count().asc()
            } else {
                Category::series.count().desc()
            }),
        };
        page_query.sort = None;
    }
    let (records, plain_sort, pagination) = resource::paginate(records, &page_query, &[], SORTABLE, "id").await?;
    let sort = sort.or(plain_sort);

    // The row menu; a merged row draws its own Manage Categories (its children picked)
    let menu = actions::row_actions(user).await?;
    let menu_names: Vec<String> = menu
        .iter()
        .map(|action| action.name.clone())
        .filter(|name| name != "manage_children")
        .collect();
    let mut manage_children = HashMap::new();
    for category in records.iter().filter(|category| category.is_merged) {
        manage_children.insert(category.id, actions::manage_children_action(category).await?);
    }

    let settings = GeneralSettings::load().await?;
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    // The columns hold the editor's wall clock, which reads back as UTC
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };
    let rows = records
        .iter()
        .map(|category| {
            let playlist = category.playlist.as_ref();
            let locked = playlist.is_some_and(|playlist| playlist.auto_sort_categories);
            let enables_all = playlist.is_some_and(|playlist| playlist.enable_series);
            let (total, enabled) = if category.is_merged {
                (
                    category.descendant_series.count() as i64,
                    category.enabled_descendant_series.count() as i64,
                )
            } else {
                (category.series.count() as i64, category.enabled_series.count() as i64)
            };
            let mut offered: Vec<&str> = menu_names.iter().map(String::as_str).collect();
            offered.push("edit");
            let managed = manage_children.get(&category.id);
            if managed.is_some() {
                offered.push("manage_children");
            }
            let mut row = Row::new(category.id.to_string())
                .cell("name", category.name.clone())
                .placeholder("name", category.name_internal.clone().unwrap_or_default())
                .cell("sort_order", decimal(&category.sort_order).to_string())
                .placeholder("sort_order", lang::get("Sort Order"))
                .cell("enabled", enables_all || category.enabled.unwrap_or(false))
                .cell("name_internal", category.name_internal.clone())
                .cell("series_count", total)
                .description("series_count", format!("Enabled: {enabled}"))
                .cell("is_merged", category.is_merged)
                .cell(
                    "parent",
                    category.parent.as_ref().and_then(|parent| parent.name.clone()),
                )
                .cell("children_count", category.is_merged.then(|| category.children.count()))
                .cell("created_at", formatted(category.created_at))
                .cell("updated_at", formatted(category.updated_at))
                .url("edit", format!("{PATH}/{}/edit", category.id))
                .actions(&offered)
                .action(actions::move_action(category));
            if let Some((action, picked)) = managed {
                row = row.action(action.clone()).value("children", picked.clone());
            }
            if locked {
                row = row.disable("sort_order").unsortable();
            }
            if enables_all {
                row = row.disable("enabled");
            }
            row
        })
        .collect();

    let playlist_choices: Vec<(String, String)> = playlists
        .iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name.clone()))
        .collect();
    let columns = vec![
        Column::text_input("name", "Name", format!("{PATH}/{{key}}/cells"))
            .sortable()
            .toggleable(),
        Column::text_input("sort_order", "Sort Order", format!("{PATH}/{{key}}/cells"))
            .sortable()
            .toggleable()
            .tooltip("Category sort order"),
        Column::toggle("enabled", "Auto Enable", format!("{PATH}/{{key}}/flags"))
            .sortable()
            .toggleable()
            .tooltip("Auto enable newly added category series"),
        Column::text("name_internal", "Default name").sortable(),
        Column::text("series_count", "Series").sortable().toggleable(),
        Column::boolean("is_merged", "Merged Category")
            .sortable()
            .toggleable()
            .tooltip("This category combines the categories merged into it."),
        Column::badge("parent", "Parent").toggleable(),
        Column::badge("children_count", "Children").sortable().toggleable(),
        Column::text("created_at", "Created at").sortable().hidden(),
        Column::text("updated_at", "Updated at").sortable().hidden(),
    ];
    Ok(Table {
        tabs,
        active_tab,
        columns,
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort,
        pagination,
        header_actions: header_actions(user, &playlist_choices).await?,
        row_actions: vec![
            Action::group("actions", "Actions", menu).icon_only(),
            Action::visit("edit", "Edit", format!("{PATH}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: bulk_actions(user).await?,
        empty: "No categories".to_owned(),
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: vec![merged_filter],
    })
}

/// `getHeaderActions()`: New Merged Category, and Find & Replace with its undo.
async fn header_actions(user: &User, playlists: &[(String, String)]) -> laravel::Result<Vec<Action>> {
    let merged = Action::post("create_merged", "New Merged Category", format!("{PATH}/merged"))
        .icon(Icon::LayoutGrid)
        .variant(Variant::Default)
        .confirm("New Merged Category", None, "Create")
        .field(Field::select("playlist_id", "Playlist", playlists.to_vec()).required())
        .field(
            Field::text("name", "Name")
                .required()
                .help("The category clients see for every series in the merged categories."),
        )
        .field(
            Field::number("sort_order", "Sort Order", Some(0), None)
                .default("9999")
                .help("Enter a number to define the sort order (e.g., 1, 2, 3). Lower numbers appear first."),
        );
    let find = find_replace::header_action(
        user,
        "categories",
        &format!("{PATH}/find-replace"),
        "Select what you would like to find and replace in your series category names.",
        playlists,
        &[],
    )
    .await?;
    let reset = find_replace::header_reset_action(
        &format!("{PATH}/find-replace-reset"),
        "Reset category names back to their original imported values. This will undo any find & replace changes for the selected source.",
        playlists,
        &[],
    );
    Ok(vec![merged, Action::group("actions", "Actions", vec![find, reset])])
}

/// `toolbarActions()`: the series actions, then the categories' own switches and Find & Replace.
async fn bulk_actions(user: &User) -> laravel::Result<Vec<Action>> {
    let mut actions = actions::bulk_actions(user).await?;
    actions.extend([
        Action::post("enable_categories", "Enable Categories", format!("{PATH}/enable"))
            .icon(Icon::CircleCheck)
            .confirm(
                "Enable Categories",
                Some("Enable the selected categories now?"),
                "Yes, enable now",
            ),
        Action::post("disable_categories", "Disable Categories", format!("{PATH}/disable"))
            .icon(Icon::CircleX)
            .confirm(
                "Disable Categories",
                Some("Disable the selected categories now?"),
                "Yes, disable now",
            ),
    ]);
    actions.push(
        find_replace::bulk_action(
            user,
            "categories",
            &format!("{PATH}/find-replace"),
            "Select what you would like to find and replace in the selected category names.",
            &[],
        )
        .await?,
    );
    actions.push(find_replace::bulk_reset_action(
        &format!("{PATH}/find-replace-reset"),
        "Reset category names back to their original imported values? This will undo any find & replace changes.",
        &[],
    ));
    Ok(actions)
}

/// The user's category.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Category> {
    owned(user).filter(Category::id.eq(id)).first().await?.or_abort(404)
}

/// The user's selected categories.
async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<Category>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(user).filter(Category::id.is_in(ids)).get().await
}

fn ids(categories: &[Category]) -> Vec<i64> {
    categories.iter().map(|category| category.id).collect()
}

/// A new merged category (`createMergedCategoryAction()`).
#[laravel::input]
#[validate(anyone)]
pub struct NewMergedCategory {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    #[validate(required, label = "Playlist")]
    playlist_id: String,
    #[validate(min_value(0), label = "Sort Order")]
    sort_order: Option<i64>,
}

/// "New Merged Category": a category others are merged into, then its edit page.
pub async fn store_merged(
    user: Authenticated<User>,
    Valid(input): Valid<NewMergedCategory>,
) -> laravel::Result<Redirect> {
    let playlist_id: i64 = input.playlist_id.parse().map_err(|_| laravel::abort(404))?;
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(playlist_id) & Playlist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let now = fresh_timestamp().await?;
    let category = laravel::model::create!(Category {
        name: Some(input.name.clone()),
        name_internal: Some(input.name.clone()),
        user_id: Some(user.id),
        playlist_id: Some(playlist.id),
        is_merged: true,
        sort_order: laravel::numeric::Decimal::from(input.sort_order.unwrap_or(9999)),
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    toast(
        "success",
        "Merged category created",
        Some(&lang::get(
            r#"Use "Manage Categories" on its row to merge categories into it."#,
        )),
    )?;
    Ok(Redirect::to(format!("{PATH}/{}/edit", category.id)))
}

/// The name and sort order cells (`TextInputColumn`s).
#[laravel::input]
#[validate(anyone)]
pub struct Cells {
    #[validate(max_length(255), label = "Name")]
    name: Sometimes<Option<String>>,
    sort_order: Sometimes<Option<String>>,
}

pub async fn cells(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Cells>,
) -> laravel::Result<Redirect> {
    let category = find(&user, id).await?;
    let mut values = db::Values::new();
    let mut dirty = false;
    if let Sometimes::Present(name) = input.name {
        // `RestoresProviderNameWhenCleared`: a cleared name goes back to the provider's
        let name = name
            .filter(|name| !name.trim().is_empty())
            .or_else(|| category.name_internal.clone().filter(|name| !name.is_empty()))
            .or_else(|| category.name.clone());
        if name != category.name {
            values = values.set("name", name);
            dirty = true;
        }
    }
    if let Sometimes::Present(order) = input.sort_order {
        laravel::abort_if(sort_locked(&category).await?, 403)?;
        // `rules(['min:0'])`
        let order = match order.as_deref().map(str::trim).filter(|order| !order.is_empty()) {
            None => 0,
            Some(order) => match order.parse::<i64>() {
                Ok(order) if order >= 0 => order,
                _ => laravel::validation::invalid!(sort_order => lang::trans(
                    "The :attribute field must be at least :min.",
                    &[("attribute", &lang::get("Sort Order")), ("min", &0)],
                )),
            },
        };
        if decimal(&category.sort_order) != order as f64 {
            values = values.set("sort_order", order);
            dirty = true;
        }
    }
    if dirty {
        Category::query()
            .filter(Category::id.eq(category.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    Ok(Redirect::back())
}

/// `isSortOrderLockedToProvider()`: its playlist's Category Auto Sort.
async fn sort_locked(category: &Category) -> laravel::Result<bool> {
    let Some(playlist_id) = category.playlist_id else {
        return Ok(false);
    };
    Ok(Playlist::query()
        .filter(Playlist::id.eq(playlist_id))
        .value(Playlist::auto_sort_categories)
        .await?
        .unwrap_or(false))
}

/// The drag sort (`reorderable('sort_order')`): the dragged page among its playlist's
/// categories, each taking a sort order they held, unless Category Auto Sort renumbers them on
/// the next sync (`sortOrderUnlocked()`).
pub async fn reorder(user: Authenticated<User>, Valid(input): Valid<Reorder>) -> laravel::Result<Redirect> {
    let keys = input.keys();
    let Some(first) = keys.first() else {
        return Ok(Redirect::back());
    };
    let category = find(&user, *first).await?;
    let Some(playlist_id) = category.playlist_id else {
        return Ok(Redirect::back());
    };
    let locked = Playlist::query()
        .filter(Playlist::id.eq(playlist_id))
        .value(Playlist::auto_sort_categories)
        .await?
        .unwrap_or(false);
    laravel::abort_if(locked, 403)?;
    let all: Vec<(i64, Option<f64>)> = owned(&user)
        .filter(Category::playlist_id.eq(playlist_id))
        .order_by(Category::sort_order.asc())
        .order_by(Category::id.asc())
        .get()
        .await?
        .iter()
        .map(|category| (category.id, Some(decimal(&category.sort_order))))
        .collect();
    list::reorder_slots("categories", "sort_order", &all, &keys).await?;
    Ok(Redirect::back())
}

/// The Auto Enable switch.
#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

pub async fn flags(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    let category = find(&user, id).await?;
    if let Some(enabled) = input.enabled.filter(|enabled| Some(*enabled) != category.enabled) {
        Category::query()
            .filter(Category::id.eq(category.id))
            .update_values(
                db::Values::new()
                    .set("enabled", enabled)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(Redirect::back())
}

async fn categories_enabled(user: &User, keys: &[String], enabled: bool) -> laravel::Result<Redirect> {
    let categories = selected(user, keys).await?;
    category_actions::set_enabled(&ids(&categories), enabled, fresh_timestamp().await?).await?;
    let (title, body) = if enabled {
        (
            "Selected categories enabled",
            "The selected categories have been enabled.",
        )
    } else {
        (
            "Selected categories disabled",
            "The selected categories have been disabled.",
        )
    };
    toast("success", title, Some(&lang::get(body)))?;
    Ok(Redirect::back())
}

pub async fn enable_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    categories_enabled(&user, &input.keys, true).await
}

pub async fn disable_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    categories_enabled(&user, &input.keys, false).await
}

/// "Find & Replace" on category names: the selected categories, or a playlist's (or every)
/// category.
async fn run_find_replace(user: &User, input: &FindReplaceForm, reset: bool) -> laravel::Result<Redirect> {
    let find = if reset { String::new() } else { input.pattern()? };
    let mut scope = Scope {
        user_id: Some(user.id),
        ..Scope::default()
    };
    if input.keys.is_empty() {
        scope.playlist_id = input.playlist_id(user).await?;
    } else {
        scope.ids = Some(ids(&selected(user, &input.keys).await?));
    }
    let job = if reset {
        "CategoryFindAndReplaceReset"
    } else {
        "CategoryFindAndReplace"
    };
    find_replace::queue(
        user,
        job,
        Options {
            target: "categories".to_owned(),
            reset,
            column: None,
            use_regex: !reset && input.use_regex,
            find_replace: find,
            replace_with: if reset {
                String::new()
            } else {
                input.replace_with.clone().unwrap_or_default()
            },
            scope,
        },
    )
    .await?;
    if reset {
        find_replace::reset_started()?;
    } else {
        find_replace::started()?;
    }
    Ok(Redirect::back())
}

pub async fn find_replace(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    run_find_replace(&user, &input, false).await
}

pub async fn find_replace_reset(
    user: Authenticated<User>,
    Valid(input): Valid<FindReplaceForm>,
) -> laravel::Result<Redirect> {
    run_find_replace(&user, &input, true).await
}
