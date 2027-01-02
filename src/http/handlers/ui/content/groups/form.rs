//! A group's edit page (`EditGroup` and `EditVodGroup`, over `GroupResource::getForm()` and
//! `VodGroupResource::getForm()`): its Group Settings, the header's menu (the row menu's
//! actions, less the stream profile), and below, its channels (`ChannelsRelationManager` and
//! `VodRelationManager`, the Live Channels and VOD tables on the group) or, for a merged group,
//! the groups merged into it (`ChildGroupsRelationManager`), with Manage Groups and Detach.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::{Sometimes, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{Kind, actions, find, move_action, row_menu, vod};
use crate::http::handlers::ui::content::channels::{self, ChannelQuery};
use crate::http::handlers::ui::content::merge;
use crate::http::handlers::ui::content::vods::{self, VodQuery};
use crate::http::handlers::ui::resource::list::{self, Reorder, Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, TableQuery, toast,
};
use crate::models::{AedProfile, Group, StreamFileSetting, User};
use crate::playlist::groups::{self as group_actions, groups};
use crate::proxy::stream_profile::StreamProfile;
use laravel::lang;

/// A group's edit page, which a category's draws too.
#[derive(Page)]
#[page("groups/Edit")]
pub struct Edit {
    pub(in crate::http::handlers::ui::content) title: String,
    pub(in crate::http::handlers::ui::content) actions: Vec<Action>,
    /// The header actions' starting values (the merge form's first failover card, the merged
    /// group's picked children).
    pub(in crate::http::handlers::ui::content) values: BTreeMap<String, Value>,
    pub(in crate::http::handlers::ui::content) form: Form,
    /// What the table below lists: the group's channels, or a merged group's children.
    pub(in crate::http::handlers::ui::content) table_title: String,
    /// Named `table` as the table reloads it.
    pub(in crate::http::handlers::ui::content) table: Table,
    /// Where the table's drag sort posts.
    pub(in crate::http::handlers::ui::content) reorder: String,
}

/// The header (`getHeaderActions()`): the row menu's actions on this group, less Set Stream
/// Profile, with Delete for a custom group; a merged group adds Manage Groups (the children
/// manager's header action).
async fn header_actions(kind: Kind, user: &User, group: &Group) -> laravel::Result<Vec<Action>> {
    let path = kind.path();
    let profiles = StreamProfile::choices(user.id).await?;
    let mut menu = actions::row_actions(kind, user).await?;
    let extra = match kind {
        Kind::Live => actions::merge_actions(user).await?,
        Kind::Vod => vod::row_actions(),
    };
    menu.extend(row_menu(kind, &profiles, extra));
    for action in &mut menu {
        if action.name == "move" {
            *action = move_action(kind, group);
        }
    }
    if group.custom {
        menu.push(
            Action::delete("delete", "Delete", format!("{path}/{}?to=index", group.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        );
    }
    let offered: Vec<String> = menu
        .iter()
        .map(|action| action.name.clone())
        .filter(|name| name != "stream_profile" && name != "manage_children")
        .collect();
    let offered: Vec<&str> = offered.iter().map(String::as_str).collect();
    let mut header = Vec::new();
    if group.is_merged {
        header.push(actions::manage_children_action(kind, group).await?.0);
    }
    header.push(
        Action::group("actions", "Actions", menu)
            .icon(Icon::Ellipsis)
            .for_record(&group.id.to_string(), &offered, &[]),
    );
    Ok(header)
}

/// The Group Settings section: a merged group has only its name and sort order.
async fn form(kind: Kind, user: &User, group: &Group) -> laravel::Result<Form> {
    let mut fields = vec![
        Field::text("name", "Name"),
        Field::number("sort_order", "Sort Order", Some(0), None)
            .help("Enter a number to define the sort order (e.g., 1, 2, 3). Lower numbers appear first."),
    ];
    let mut values = BTreeMap::from([
        ("name".to_owned(), json!(group.name)),
        (
            "sort_order".to_owned(),
            json!(group_actions::decimal(&group.sort_order).trunc() as i64),
        ),
    ]);
    if !group.is_merged {
        fields.insert(
            1,
            Field::toggle("enabled", "Auto Enable New Channels")
                .help("Automatically enable newly added channels to this group."),
        );
        values.insert("enabled".to_owned(), json!(group.enabled.unwrap_or(false)));
        match kind {
            Kind::Live => {
                fields.push(
                    Field::toggle("sports_only", "Sports Only")
                        .help("Keep channels in this group out of playlist outputs and channel lists while allowing Sports matching and playback."),
                );
                values.insert("sports_only".to_owned(), json!(group.sports_only));
                fields.push(
                    Field::select(
                        "aed_profile_id",
                        "AED Profile (Advanced EPG Dummy)",
                        AedProfile::choices(user.id).await?,
                    )
                    .placeholder("None - use standard dummy EPG")
                    .help("Channels in this group will use this profile to extract smart EPG data from their stream title. Individual channels can override this."),
                );
                values.insert(
                    "aed_profile_id".to_owned(),
                    json!(group.aed_profile_id.map(|id| id.to_string())),
                );
            }
            Kind::Vod => {
                fields.push(
                    Field::select(
                        "stream_file_setting_id",
                        "Stream File Setting",
                        StreamFileSetting::choices(user.id, "vod").await?,
                    )
                    .help("Select a Stream File Setting profile for all VOD channels in this group. VOD-level settings take priority. Leave empty to use global settings."),
                );
                values.insert(
                    "stream_file_setting_id".to_owned(),
                    json!(group.stream_file_setting_id.map(|id| id.to_string())),
                );
            }
        }
    }
    Ok(Form {
        url: format!("{}/{}", kind.path(), group.id),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "general",
            "General",
            vec![FormSection::new(Some("Group Settings"), fields).columns(2)],
        )],
        values,
        submit_label: "Save changes".to_owned(),
    }
    .rules_from::<GroupForm>())
}

async fn page(kind: Kind, user: &User, group: Group, table: Table) -> laravel::Result<Response> {
    let mut values = BTreeMap::new();
    if kind == Kind::Live {
        values.insert("failover_playlists".to_owned(), merge::failover_default());
    }
    if group.is_merged {
        let (_, picked) = actions::manage_children_action(kind, &group).await?;
        values.insert("children".to_owned(), json!(picked));
    }
    let table_title = if group.is_merged {
        "Merged Groups"
    } else {
        match kind {
            Kind::Live => "Live Channels",
            Kind::Vod => "VOD Channels",
        }
    };
    Ok(Edit {
        title: group.name.clone().unwrap_or_default(),
        actions: header_actions(kind, user, &group).await?,
        values,
        form: form(kind, user, &group).await?,
        table_title: lang::get!(table_title),
        reorder: format!("{}/{}/reorder", kind.path(), group.id),
        table,
    }
    .render()
    .into_response())
}

pub async fn reorder(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    reorder_kind(Kind::Live, &user, id, &input).await
}

pub async fn vod_reorder(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    reorder_kind(Kind::Vod, &user, id, &input).await
}

/// The table's drag sort: a merged group's children renumbered `1..N` (`ChildGroupsRelationManager`'s
/// `reorderable('sort_order')`), else the dragged page of channels taking the sort orders they
/// held (`PreservesSortSlotsOnReorder`), as `sort` places them among the playlist's other groups'.
async fn reorder_kind(kind: Kind, user: &User, id: i64, input: &Reorder) -> laravel::Result<Redirect> {
    let group = find(user, kind, id).await?;
    let keys = input.keys();
    if group.is_merged {
        let all: Vec<i64> = groups()
            .filter(Group::parent_id.eq(group.id))
            .order_by(Group::sort_order.asc())
            .order_by(Group::id.asc())
            .pluck(Group::id)
            .await?;
        let dragged: Vec<i64> = keys.into_iter().filter(|key| all.contains(key)).collect();
        list::reorder("groups", "sort_order", all, &dragged).await?;
    } else {
        let all = sort_slots(
            db::table("channels")
                .filter(col("user_id").eq(user.id))
                .filter(col("group_id").eq(group.id))
                .filter(col("is_vod").eq(kind.vod())),
        )
        .await?;
        list::reorder_slots("channels", "sort", &all, &keys).await?;
    }
    Ok(Redirect::back())
}

/// The rows' ids and sort orders, by sort order (the tables' default), ids only so a group of
/// thousands stays light.
async fn sort_slots(rows: db::Builder) -> laravel::Result<Vec<(i64, Option<f64>)>> {
    Ok(rows
        .select(["id", "sort"])
        .order_by(col("sort").asc())
        .order_by(col("id").asc())
        .get::<(i64, Option<laravel::numeric::Decimal>)>()
        .await?
        .into_iter()
        .map(|(id, sort)| (id, sort.as_ref().map(group_actions::decimal)))
        .collect())
}

/// The live group's edit page.
pub async fn edit(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<ChannelQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let group = find(&user, Kind::Live, id).await?;
    let table = if group.is_merged {
        children_table(Kind::Live, &group, &query.table()).await?
    } else {
        let root_url = crate::http::base_url::root_url(&request);
        channels::group_table(&user, group.id, &query, &root_url).await?
    };
    page(Kind::Live, &user, group, table).await
}

/// The VOD group's edit page.
pub async fn vod_edit(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<VodQuery>,
    request: Request,
) -> laravel::Result<Response> {
    let group = find(&user, Kind::Vod, id).await?;
    let table = if group.is_merged {
        children_table(Kind::Vod, &group, &query.table()).await?
    } else {
        let root_url = crate::http::base_url::root_url(&request);
        vods::group_table(&user, group.id, &query, &root_url).await?
    };
    page(Kind::Vod, &user, group, table).await
}

/// The children's sortable columns.
const CHILD_SORTABLE: &[&str] = &["name", "name_internal", "sort_order"];

/// `ChildGroupsRelationManager::table()`: the groups merged into it, by sort order.
async fn children_table(kind: Kind, group: &Group, query: &TableQuery) -> laravel::Result<Table> {
    let path = kind.path();
    let mut records = groups()
        .filter(Group::parent_id.eq(group.id))
        .with_count(Group::channels)
        .order_by(Group::sort_order.asc());
    let mut page_query = query.clone();
    if let Some(search) = page_query.search() {
        records = records.filter(db::any([
            col("name").contains(search),
            col("name_internal").contains(search),
        ]));
        page_query.search = None;
    }
    let sortable = [CHILD_SORTABLE, &["channels_count"]].concat();
    let sort = page_query.sort(&sortable);
    if let Some(sort) = sort.as_ref().filter(|sort| sort.column == "channels_count") {
        records = records.unordered().order_by(match sort.direction {
            resource::Direction::Asc => Group::channels.count().asc(),
            resource::Direction::Desc => Group::channels.count().desc(),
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
                .cell("channels_count", child.channels.count() as i64)
                .cell("sort_order", group_actions::decimal(&child.sort_order).to_string())
                .actions(&["detach"])
                .action(
                    Action::post("detach", "Detach", format!("{path}/{}/detach", child.id))
                        .icon(Icon::Unlink)
                        .icon_only()
                        .confirm(
                            &lang::get!("Detach :name", name = name),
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
            Column::badge("channels_count", "Channels").sortable(),
            Column::text("sort_order", "Sort Order").sortable(),
        ],
        rows,
        search: query.search.clone().filter(|search| !search.trim().is_empty()),
        searchable: true,
        sort: sort.or(plain_sort),
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::post("detach", "Detach", format!("{path}/{{key}}/detach"))
                .icon(Icon::Unlink)
                .icon_only()
                .confirm("Detach", Some("Are you sure you would like to do this?"), "Detach"),
        ],
        bulk_actions: vec![
            Action::post("detach", "Detach selected", format!("{path}/detach"))
                .icon(Icon::Unlink)
                .confirm(
                    "Detach selected groups",
                    Some("Are you sure you would like to do this?"),
                    "Detach",
                ),
        ],
        empty: "No groups".to_owned(),
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
    })
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct GroupForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<Option<String>>,
    enabled: Sometimes<bool>,
    sports_only: Sometimes<bool>,
    #[validate(required, min_value(0), label = "Sort Order")]
    sort_order: Sometimes<Option<i64>>,
    aed_profile_id: Sometimes<Option<String>>,
    stream_file_setting_id: Sometimes<Option<String>>,
}

fn id_of(value: Option<String>) -> Option<i64> {
    value.and_then(|value| value.trim().parse().ok())
}

async fn update_kind(kind: Kind, user: &User, id: i64, input: GroupForm) -> laravel::Result<Redirect> {
    let group = find(user, kind, id).await?;
    let mut values = Values::new();
    let mut dirty = false;
    let mut changes = crate::playlist::groups::Changes::default();
    if let Sometimes::Present(Some(name)) = input.name
        && Some(&name) != group.name.as_ref()
    {
        values = values.set("name", name.clone());
        changes.name = Some(Some(name));
        dirty = true;
    }
    if let Sometimes::Present(Some(order)) = input.sort_order
        && group_actions::decimal(&group.sort_order) != order as f64
    {
        values = values.set("sort_order", order);
        dirty = true;
    }
    if !group.is_merged {
        if let Sometimes::Present(enabled) = input.enabled
            && Some(enabled) != group.enabled
        {
            values = values.set("enabled", enabled);
            dirty = true;
        }
        if kind == Kind::Live
            && let Sometimes::Present(sports_only) = input.sports_only
            && sports_only != group.sports_only
        {
            values = values.set("sports_only", sports_only);
            dirty = true;
        }
        if kind == Kind::Live
            && let Sometimes::Present(profile) = input.aed_profile_id
        {
            let profile = id_of(profile);
            if let Some(id) = profile
                && !AedProfile::query()
                    .filter(AedProfile::id.eq(id) & AedProfile::user_id.eq(user.id))
                    .exists()
                    .await?
            {
                invalid!(aed_profile_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("AED Profile (Advanced EPG Dummy)")));
            }
            if profile != group.aed_profile_id {
                values = values.set("aed_profile_id", profile);
                changes.aed_profile = true;
                dirty = true;
            }
        }
        if kind == Kind::Vod
            && let Sometimes::Present(setting) = input.stream_file_setting_id
        {
            let setting = id_of(setting);
            if let Some(id) = setting
                && !StreamFileSetting::owned_by(id, user.id, "vod").await?
            {
                invalid!(stream_file_setting_id => lang::get!("The selected :attribute is invalid.", attribute = lang::get!("Stream File Setting")));
            }
            if setting != group.stream_file_setting_id {
                values = values.set("stream_file_setting_id", setting);
                dirty = true;
            }
        }
    }
    if dirty {
        let now = fresh_timestamp().await?;
        groups()
            .filter(Group::id.eq(group.id))
            .update_values(values.set("updated_at", now))
            .await?;
        crate::playlist::groups::updated(&group, changes, now).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<GroupForm>,
) -> laravel::Result<Redirect> {
    update_kind(Kind::Live, &user, id, input).await
}

pub async fn vod_update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<GroupForm>,
) -> laravel::Result<Redirect> {
    update_kind(Kind::Vod, &user, id, input).await
}

/// `DissociateAction`: the children leave their merged group.
async fn detach(kind: Kind, user: &User, ids: Vec<i64>) -> laravel::Result<()> {
    let ids: Vec<i64> = super::owned(user, kind)
        .filter(Group::id.is_in(ids))
        .filter(Group::parent_id.is_not_null())
        .pluck(Group::id)
        .await?;
    if !ids.is_empty() {
        groups()
            .filter(Group::id.is_in(ids))
            .update_values(
                Values::new()
                    .set("parent_id", None::<i64>)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(())
}

async fn detach_one(kind: Kind, user: &User, id: i64) -> laravel::Result<Redirect> {
    detach(kind, user, vec![id]).await?;
    toast("success", "Group detached", None)?;
    Ok(Redirect::back())
}

async fn detach_selected(kind: Kind, user: &User, keys: &[String]) -> laravel::Result<Redirect> {
    detach(kind, user, keys.iter().filter_map(|key| key.parse().ok()).collect()).await?;
    toast("success", "Groups detached", None)?;
    Ok(Redirect::back())
}

pub async fn detach_live(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    detach_one(Kind::Live, &user, id).await
}

pub async fn vod_detach(user: Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    detach_one(Kind::Vod, &user, id).await
}

pub async fn detach_selected_live(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    detach_selected(Kind::Live, &user, &input.keys).await
}

pub async fn vod_detach_selected(
    user: Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    detach_selected(Kind::Vod, &user, &input.keys).await
}
