//! The groups' "Add to" actions: Add to Custom Playlist and Add to Bouquet (row and bulk), and
//! the merged groups' Manage Groups (row) and Add to Merged Group (bulk)
//! (`MergedGroupService::manageChildrenAction()`, `addToMergedGroupBulkAction()`).

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::prelude::*;

use super::{Kind, find, owned, selected};
use crate::http::handlers::ui::content::add_to::{self, BouquetForm, CategoriesQuery, CustomPlaylistForm, Item};
use crate::http::handlers::ui::content::merge::{self, Content, MergeForm, UnmergeForm};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, Icon, Picked, TableSelectColumn, TableSelectPage, TableSelectQuery, TableSelectRow, toast,
};
use crate::models::{Group, User};
use crate::playlist::bouquets::Named;
use crate::playlist::groups as group_actions;
use crate::support::lang;

impl Kind {
    fn item(self) -> Item {
        match self {
            Self::Live => Item::Channel,
            Self::Vod => Item::Vod,
        }
    }
}

/// The row menu's "Add to" actions, first in it: custom playlist, bouquet, and (merged rows
/// only, drawn per row by [`manage_children_action`]) Manage Groups.
pub(super) async fn row_actions(kind: Kind, user: &User) -> laravel::Result<Vec<Action>> {
    let path = kind.path();
    Ok(vec![
        add_to::custom_playlist_action(
            user,
            format!("{path}/{{key}}/custom-playlist"),
            &format!("{path}/custom-playlist-categories"),
            kind.item(),
            false,
        )
        .await?,
        add_to::bouquet_action(
            user,
            format!("{path}/{{key}}/bouquet"),
            "Add this group to the chosen bouquet.",
        )
        .await?,
        Action::post("manage_children", "Manage Groups", format!("{path}/{{key}}/children")).icon(Icon::SquarePlus),
    ])
}

/// The bulk "Add to" actions: custom playlist and bouquet, then Add to Merged Group.
pub(super) async fn bulk_actions(kind: Kind, user: &User) -> laravel::Result<(Vec<Action>, Action)> {
    let path = kind.path();
    let merged = Action::post(
        "add_to_merged_group",
        "Add to Merged Group",
        format!("{path}/merged-group"),
    )
    .icon(Icon::LayoutGrid)
    .confirm(
        "Add to Merged Group",
        Some("Groups from a different playlist than the merged group are skipped. Channels are not affected."),
        "Confirm",
    )
    .field(Field::select("merged_group_id", "Merged Group", merged_groups(kind, user).await?).required());
    Ok((
        vec![
            add_to::custom_playlist_action(
                user,
                format!("{path}/custom-playlist"),
                &format!("{path}/custom-playlist-categories"),
                kind.item(),
                true,
            )
            .await?,
            add_to::bouquet_action(
                user,
                format!("{path}/bouquet"),
                "Add the selected group(s) to the chosen bouquet.",
            )
            .await?,
        ],
        merged,
    ))
}

/// The user's merged groups of `kind`, labeled "name (playlist)".
async fn merged_groups(kind: Kind, user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(owned(user, kind)
        .filter(Group::is_merged.eq(true))
        .with(Group::playlist)
        .order_by(Group::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|group| {
            let playlist = group
                .playlist
                .as_ref()
                .map(|playlist| playlist.name.clone())
                .unwrap_or_default();
            (
                group.id.to_string(),
                format!("{} ({playlist})", group.name.clone().unwrap_or_default()),
            )
        })
        .collect())
}

/// "Manage Groups" for a merged group: its children picked from its playlist's groups.
pub(super) async fn manage_children_action(kind: Kind, group: &Group) -> laravel::Result<(Action, Vec<String>)> {
    let path = kind.path();
    let children = group_actions::groups()
        .filter(Group::parent_id.eq(group.id))
        .order_by(Group::id.asc())
        .get()
        .await?;
    let picked: Vec<String> = children.iter().map(|child| child.id.to_string()).collect();
    let labels: BTreeMap<String, String> = children
        .into_iter()
        .map(|child| (child.id.to_string(), child.name.unwrap_or_default()))
        .collect();
    let action = Action::post(
        "manage_children",
        "Manage Groups",
        format!("{path}/{}/children", group.id),
    )
    .icon(Icon::SquarePlus)
    .confirm("Manage Groups", None, "Save")
    .field(Field::table_select(
        "children",
        "Groups to merge",
        format!("{path}/{}/children-table", group.id),
        vec![
            TableSelectColumn::new("name", "Group").sortable(),
            TableSelectColumn::new("channels_count", "Channels").sortable(),
            TableSelectColumn::new("parent", "Currently merged into"),
        ],
        labels,
        "Select groups",
        "Search groups",
    ));
    Ok((action, picked))
}

/// `MergedGroupChildrenTable`: the merged group's candidate children, every non-merged group of
/// its type on its playlist, searched by name or default name.
async fn children_table(
    kind: Kind,
    user: &User,
    id: i64,
    query: &TableSelectQuery,
) -> laravel::Result<TableSelectPage> {
    let merged = find(user, kind, id).await?;
    let mut builder = owned(user, kind)
        .filter(Group::is_merged.eq(false))
        .with(Group::parent)
        .with_count(Group::channels);
    if let Some(playlist_id) = merged.playlist_id {
        builder = builder.filter(Group::playlist_id.eq(playlist_id));
    }
    if let Some(search) = query.search() {
        builder = builder.filter(col("name").contains(search) | col("name_internal").contains(search));
    }
    let picked: Vec<i64> = query.picked.iter().filter_map(|id| id.parse().ok()).collect();
    builder = match query.picked() {
        Picked::Only => builder.filter(Group::id.is_in(picked)),
        Picked::Not => builder.filter(Group::id.is_not_in(picked)),
        Picked::All => builder,
    };
    builder = match (query.sort_by(&["name", "channels_count"]), query.descending) {
        (Some("channels_count"), false) => builder.order_by(Group::channels.count().asc()),
        (Some("channels_count"), true) => builder.order_by(Group::channels.count().desc()),
        (_, true) if query.sort.is_some() => builder.order_by(Group::name.desc()),
        _ => builder.order_by(Group::name.asc()),
    };
    let page = builder
        .order_by(Group::id.asc())
        .paginate(query.per_page())
        .page(Some(query.page))
        .await?;
    let total = page.total() as u64;
    let rows = page
        .into_items()
        .into_iter()
        .map(|group| {
            let name = group
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .or_else(|| group.name_internal.clone())
                .unwrap_or_default();
            let parent = group
                .parent
                .as_ref()
                .and_then(|parent| parent.name.clone())
                .unwrap_or_else(|| lang::get("Not merged"));
            TableSelectRow {
                value: group.id.to_string(),
                label: name.clone(),
                cells: BTreeMap::from([
                    ("name".to_owned(), name),
                    ("channels_count".to_owned(), group.channels.count().to_string()),
                    ("parent".to_owned(), parent),
                ]),
            }
        })
        .collect();
    Ok(TableSelectPage { rows, total })
}

pub async fn children_table_live(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    Ok(Json(children_table(Kind::Live, &user, id, &query).await?))
}

pub async fn children_table_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(query): Valid<TableSelectQuery>,
) -> laravel::Result<Json<TableSelectPage>> {
    Ok(Json(children_table(Kind::Vod, &user, id, &query).await?))
}

/// What "Manage Groups" posts.
#[laravel::input]
#[validate(anyone)]
pub struct ChildrenForm {
    #[serde(default)]
    children: Vec<String>,
}

async fn manage_children(kind: Kind, user: &User, id: i64, input: &ChildrenForm) -> laravel::Result<Redirect> {
    let merged = find(user, kind, id).await?;
    laravel::abort_unless(merged.is_merged, 404)?;
    let children: Vec<i64> = input.children.iter().filter_map(|id| id.parse().ok()).collect();
    let count = group_actions::merge_children(&merged, &children, true, fresh_timestamp().await?).await?;
    let name = merged.name.unwrap_or_default();
    toast(
        "success",
        "Merged group updated",
        Some(&lang::choice(
            ":count group merged into :name|:count groups merged into :name",
            count,
            &[("count", &count), ("name", &name)],
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn manage_children_live(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChildrenForm>,
) -> laravel::Result<Redirect> {
    manage_children(Kind::Live, &user, id, &input).await
}

pub async fn manage_children_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ChildrenForm>,
) -> laravel::Result<Redirect> {
    manage_children(Kind::Vod, &user, id, &input).await
}

/// What "Add to Merged Group" posts.
#[laravel::input]
#[validate(anyone)]
pub struct MergedGroupForm {
    #[validate(required)]
    keys: Vec<String>,
    #[validate(required, label = "Merged Group")]
    merged_group_id: String,
}

async fn add_to_merged_group(kind: Kind, user: &User, input: &MergedGroupForm) -> laravel::Result<Redirect> {
    let id: i64 = input.merged_group_id.parse().map_err(|_| laravel::abort(404))?;
    let merged = find(user, kind, id).await?;
    let children: Vec<i64> = selected(user, kind, &input.keys)
        .await?
        .iter()
        .map(|group| group.id)
        .collect();
    let count = group_actions::merge_children(&merged, &children, false, fresh_timestamp().await?).await?;
    let name = merged.name.unwrap_or_default();
    toast(
        "success",
        "Added to merged group",
        Some(&lang::choice(
            ":name now merges :count group|:name now merges :count groups",
            count,
            &[("name", &name), ("count", &count)],
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn add_to_merged_group_live(
    user: Authenticated<User>,
    Valid(input): Valid<MergedGroupForm>,
) -> laravel::Result<Redirect> {
    add_to_merged_group(Kind::Live, &user, &input).await
}

pub async fn add_to_merged_group_vod(
    user: Authenticated<User>,
    Valid(input): Valid<MergedGroupForm>,
) -> laravel::Result<Redirect> {
    add_to_merged_group(Kind::Vod, &user, &input).await
}

/// The groups a custom playlist or bouquet add takes: the one, or the selected.
async fn targets(kind: Kind, user: &User, id: Option<i64>, keys: &[String]) -> laravel::Result<Vec<Group>> {
    Ok(match id {
        Some(id) => vec![find(user, kind, id).await?],
        None => {
            let mut groups = selected(user, kind, keys).await?;
            groups.sort_by_key(|group| keys.iter().position(|key| *key == group.id.to_string()));
            groups
        }
    })
}

async fn custom_playlist(
    kind: Kind,
    user: &User,
    id: Option<i64>,
    input: &CustomPlaylistForm,
) -> laravel::Result<Redirect> {
    let groups = targets(kind, user, id, &input.keys).await?;
    laravel::abort_if(groups.is_empty(), 404)?;
    let ids = groups.iter().map(|group| group.id).collect();
    add_to::add_to_custom_playlist(user, input, ids, kind.item()).await
}

pub async fn custom_playlist_live(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(Kind::Live, &user, Some(id), &input).await
}

pub async fn custom_playlist_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(Kind::Vod, &user, Some(id), &input).await
}

pub async fn custom_playlist_selected_live(
    user: Authenticated<User>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(Kind::Live, &user, None, &input).await
}

pub async fn custom_playlist_selected_vod(
    user: Authenticated<User>,
    Valid(input): Valid<CustomPlaylistForm>,
) -> laravel::Result<Redirect> {
    custom_playlist(Kind::Vod, &user, None, &input).await
}

pub async fn custom_playlist_categories_live(
    user: Authenticated<User>,
    Query(query): Query<CategoriesQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(add_to::categories(&user, &query, Item::Channel).await?))
}

pub async fn custom_playlist_categories_vod(
    user: Authenticated<User>,
    Query(query): Query<CategoriesQuery>,
) -> laravel::Result<Json<Vec<Choice>>> {
    Ok(Json(add_to::categories(&user, &query, Item::Vod).await?))
}

async fn bouquet(kind: Kind, user: &User, id: Option<i64>, input: &BouquetForm) -> laravel::Result<Redirect> {
    let groups = targets(kind, user, id, &input.keys).await?;
    laravel::abort_if(groups.is_empty(), 404)?;
    let records = groups
        .into_iter()
        .map(|group| Named {
            playlist_id: group.playlist_id,
            name: group.name_internal.or(group.name),
        })
        .collect();
    add_to::add_to_bouquet(user, input, kind.r#type(), records).await
}

pub async fn bouquet_live(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(Kind::Live, &user, Some(id), &input).await
}

pub async fn bouquet_vod(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(Kind::Vod, &user, Some(id), &input).await
}

pub async fn bouquet_selected_live(
    user: Authenticated<User>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(Kind::Live, &user, None, &input).await
}

pub async fn bouquet_selected_vod(
    user: Authenticated<User>,
    Valid(input): Valid<BouquetForm>,
) -> laravel::Result<Redirect> {
    bouquet(Kind::Vod, &user, None, &input).await
}

/// Merge Same ID and Unmerge Same ID, for a live group only (`getMergeAction(groupScoped: true)`).
pub(super) async fn merge_actions(kind: Kind, user: &User) -> laravel::Result<Vec<Action>> {
    if kind != Kind::Live {
        return Ok(Vec::new());
    }
    let path = kind.path();
    Ok(vec![
        merge::merge_action(
            user,
            format!("{path}/{{key}}/merge"),
            Content::Live,
            "Merge all channels with the same ID in this group into a single channel with failover.",
        )
        .await?,
        merge::unmerge_group_action(format!("{path}/{{key}}/unmerge")),
    ])
}

pub async fn merge_group(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<MergeForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    merge::merge(&user, &input, Content::Live, Some(&group)).await?;
    merge::group_started(false)?;
    Ok(Redirect::back())
}

pub async fn unmerge_group(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<UnmergeForm>,
) -> laravel::Result<Redirect> {
    let group = find(&user, Kind::Live, id).await?;
    merge::unmerge_group(&user, &input, &group).await?;
    merge::group_started(true)?;
    Ok(Redirect::back())
}
