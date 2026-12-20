//! A category's edit page (`EditCategory`, over `CategoryResource::form()`): its Category
//! Settings, the header's menu (the row menu's actions), and below, its series
//! (`SeriesRelationManager`, the Series table on the category) or, for a merged category, the
//! categories merged into it (`ChildCategoriesRelationManager`), with Manage Categories and Detach.
//! It draws as a group's edit page.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::{Sometimes, invalid};
use serde_json::json;

use super::{PATH, actions, find, owned};
use crate::http::handlers::ui::content::groups::form::Edit;
use crate::http::handlers::ui::content::series::{self, SeriesQuery};
use crate::http::handlers::ui::resource::list::{self, Reorder, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableQuery, toast,
};
use crate::models::{Category, Series, StreamFileSetting, User};
use crate::playlist::groups::decimal;
use crate::support::lang;

/// The header (`getHeaderActions()`): the row menu's actions on this category; a merged
/// category adds Manage Categories (the children manager's header action).
async fn header_actions(user: &User, category: &Category) -> laravel::Result<Vec<Action>> {
    let mut menu = actions::row_actions(user).await?;
    menu.retain(|action| action.name != "manage_children");
    for action in &mut menu {
        if action.name == "move" {
            *action = actions::move_action(category);
        }
    }
    let offered: Vec<String> = menu.iter().map(|action| action.name.clone()).collect();
    let offered: Vec<&str> = offered.iter().map(String::as_str).collect();
    let mut header = Vec::new();
    if category.is_merged {
        header.push(actions::manage_children_action(category).await?.0);
    }
    header.push(
        Action::group("actions", "Actions", menu)
            .icon(Icon::Ellipsis)
            .for_record(&category.id.to_string(), &offered, &[]),
    );
    Ok(header)
}

/// The Category Settings section: a merged category has only its name and sort order.
async fn form(user: &User, category: &Category) -> laravel::Result<Form> {
    let mut fields = vec![
        Field::text("name", "Name").required(),
        Field::number("sort_order", "Sort Order", Some(0), None)
            .required()
            .help("Enter a number to define the sort order (e.g., 1, 2, 3). Lower numbers appear first."),
    ];
    let mut values = BTreeMap::from([
        ("name".to_owned(), json!(category.name)),
        (
            "sort_order".to_owned(),
            json!(decimal(&category.sort_order).trunc() as i64),
        ),
    ]);
    if !category.is_merged {
        fields.insert(
            1,
            Field::toggle("enabled", "Auto Enable New Channels")
                .help("Automatically enable newly added channels to this group."),
        );
        values.insert("enabled".to_owned(), json!(category.enabled.unwrap_or(false)));
        fields.push(
            Field::select(
                "stream_file_setting_id",
                "Stream File Setting Profile",
                StreamFileSetting::choices(user.id, "series").await?,
            )
            .help("Select a Stream File Setting profile for all series in this category. Series-level settings take priority. Leave empty to use global settings."),
        );
        values.insert(
            "stream_file_setting_id".to_owned(),
            json!(category.stream_file_setting_id.map(|id| id.to_string())),
        );
    }
    Ok(Form {
        url: format!("{PATH}/{}", category.id),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "general",
            "General",
            vec![FormSection::new(Some("Category Settings"), fields).columns(2)],
        )],
        values,
        submit_label: "Save changes".to_owned(),
    })
}

/// The category's edit page.
pub async fn edit(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<SeriesQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let category = find(&user, id).await?;
    let mut values = BTreeMap::new();
    let table = if category.is_merged {
        let (_, picked) = actions::manage_children_action(&category).await?;
        values.insert("children".to_owned(), json!(picked));
        children_table(&category, &query.table()).await?
    } else {
        let root_url = crate::http::base_url::root_url(&request);
        series::category_table(&user, category.id, &query, &root_url).await?
    };
    Ok(Edit {
        title: category.name.clone().unwrap_or_default(),
        actions: header_actions(&user, &category).await?,
        values,
        form: form(&user, &category).await?,
        table_title: lang::get(if category.is_merged {
            "Merged Categories"
        } else {
            "Series"
        }),
        table,
        reorder: format!("{PATH}/{}/reorder", category.id),
    }
    .render()
    .into_response())
}

/// The table's drag sort, renumbering `1..N` as Filament's `reorderable()` did: a merged
/// category's children (`ChildCategoriesRelationManager`), else its series
/// (`SeriesRelationManager`'s `reorderable('sort')`).
pub async fn reorder(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    let category = find(&user, id).await?;
    let (table, column, all) = if category.is_merged {
        let all = Category::query()
            .filter(Category::parent_id.eq(category.id))
            .order_by(Category::sort_order.asc())
            .order_by(Category::id.asc())
            .pluck(Category::id)
            .await?;
        ("categories", "sort_order", all)
    } else {
        let all = Series::query()
            .filter(Series::user_id.eq(user.id) & Series::category_id.eq(category.id))
            .order_by(Series::sort.asc())
            .order_by(Series::id.asc())
            .pluck(Series::id)
            .await?;
        ("series", "sort", all)
    };
    let dragged: Vec<i64> = input.keys().into_iter().filter(|key| all.contains(key)).collect();
    list::reorder(table, column, all, &dragged).await?;
    Ok(Redirect::back())
}

/// The children's sortable columns.
const CHILD_SORTABLE: &[&str] = &["name", "name_internal", "sort_order"];

/// `ChildCategoriesRelationManager::table()`: the categories merged into it, by sort order.
async fn children_table(category: &Category, query: &TableQuery) -> laravel::Result<Table> {
    let mut records = Category::query()
        .filter(Category::parent_id.eq(category.id))
        .with_count(Category::series)
        .order_by(Category::sort_order.asc());
    let mut page_query = query.clone();
    if let Some(search) = page_query.search() {
        records = records.filter(db::any([
            col("name").contains(search),
            col("name_internal").contains(search),
        ]));
        page_query.search = None;
    }
    let sortable = [CHILD_SORTABLE, &["series_count"]].concat();
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref().filter(|sort| sort.column == "series_count") {
        records = records.unordered().order_by(match sort.direction {
            resource::Direction::Asc => Category::series.count().asc(),
            resource::Direction::Desc => Category::series.count().desc(),
        });
        page_query.sort = None;
    }
    let (records, plain_sort, pagination) = resource::paginate(records, &page_query, &[], CHILD_SORTABLE, "id").await?;
    let rows = records
        .iter()
        .map(|child| {
            let name = child
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .or_else(|| child.name_internal.clone())
                .unwrap_or_default();
            Row::new(child.id.to_string())
                .cell("name", name.clone())
                .cell("name_internal", child.name_internal.clone())
                .cell("series_count", child.series.count() as i64)
                .cell("sort_order", decimal(&child.sort_order).to_string())
                .actions(&["detach"])
                .action(
                    Action::post("detach", "Detach", format!("{PATH}/{}/detach", child.id))
                        .icon(Icon::Unlink)
                        .icon_only()
                        .confirm(
                            &lang::trans("Detach :name", &[("name", &name)]),
                            Some("Are you sure you would like to do this?"),
                            "Detach",
                        ),
                )
        })
        .collect();
    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("name_internal", "Default name").sortable().toggleable(),
            Column::badge("series_count", "Series").sortable(),
            Column::text("sort_order", "Sort Order").sortable(),
        ],
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort: sort.or(plain_sort),
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::post("detach", "Detach", format!("{PATH}/{{key}}/detach"))
                .icon(Icon::Unlink)
                .icon_only()
                .confirm("Detach", Some("Are you sure you would like to do this?"), "Detach"),
        ],
        bulk_actions: vec![
            Action::post("detach", "Detach selected", format!("{PATH}/detach"))
                .icon(Icon::Unlink)
                .confirm(
                    "Detach selected categories",
                    Some("Are you sure you would like to do this?"),
                    "Detach",
                ),
        ],
        empty: "No categories".to_owned(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
    })
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct CategoryForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<Option<String>>,
    enabled: Sometimes<bool>,
    #[validate(required, min_value(0), label = "Sort Order")]
    sort_order: Sometimes<Option<i64>>,
    stream_file_setting_id: Sometimes<Option<String>>,
}

pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CategoryForm>,
) -> laravel::Result<Redirect> {
    let category = find(&user, id).await?;
    let mut values = Values::new();
    let mut dirty = false;
    if let Sometimes::Present(Some(name)) = input.name
        && Some(&name) != category.name.as_ref()
    {
        values = values.set("name", name);
        dirty = true;
    }
    if let Sometimes::Present(Some(order)) = input.sort_order
        && decimal(&category.sort_order) != order as f64
    {
        values = values.set("sort_order", order);
        dirty = true;
    }
    if !category.is_merged {
        if let Sometimes::Present(enabled) = input.enabled
            && Some(enabled) != category.enabled
        {
            values = values.set("enabled", enabled);
            dirty = true;
        }
        if let Sometimes::Present(setting) = input.stream_file_setting_id {
            let setting = setting.and_then(|value| value.trim().parse::<i64>().ok());
            if let Some(id) = setting
                && !StreamFileSetting::owned_by(id, user.id, "series").await?
            {
                invalid!(stream_file_setting_id => lang::trans("The selected :attribute is invalid.", &[("attribute", &lang::get("Stream File Setting Profile"))]));
            }
            if setting != category.stream_file_setting_id {
                values = values.set("stream_file_setting_id", setting);
                dirty = true;
            }
        }
    }
    if dirty {
        Category::query()
            .filter(Category::id.eq(category.id))
            .update_values(values.set("updated_at", fresh_timestamp().await?))
            .await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// `DissociateAction`: the children leave their merged category.
async fn detach(user: &User, ids: Vec<i64>) -> laravel::Result<()> {
    let ids: Vec<i64> = owned(user)
        .filter(Category::id.is_in(ids))
        .filter(Category::parent_id.is_not_null())
        .pluck(Category::id)
        .await?;
    if !ids.is_empty() {
        Category::query()
            .filter(Category::id.is_in(ids))
            .update_values(
                Values::new()
                    .set("parent_id", None::<i64>)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(())
}

pub async fn detach_one(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    detach(&user, vec![id]).await?;
    toast("success", "Category detached", None)?;
    Ok(Redirect::back())
}

pub async fn detach_selected(user: Authenticated<User>, Valid(input): Valid<Selected>) -> laravel::Result<Redirect> {
    detach(&user, input.keys.iter().filter_map(|key| key.parse().ok()).collect()).await?;
    toast("success", "Categories detached", None)?;
    Ok(Redirect::back())
}
