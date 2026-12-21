//! A custom playlist's own groups and categories (`GroupsRelationManager`,
//! `CategoriesRelationManager`): Spatie tags typed by its UUID (a category's with `-category`),
//! named in the app locale, created, renamed and deleted here.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::validation::Sometimes;

use super::super::combined::{self, CombinedPlaylist};
use super::KIND;
use crate::custom_playlist::auto_sync::{attach_tag, create_tag, rename_tag};
use crate::custom_playlist::duplicate::tags_of;
use crate::http::handlers::ui::resource::list::{self, Reorder, Selected};
use crate::http::handlers::ui::resource::{
    Action, Column, Field, Icon, Listing, Row, SortKey, Table, TableQuery, Variant, toast,
};
use crate::models::User;
use crate::support::lang;

/// Groups or categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TagKind {
    Groups,
    Categories,
}

impl TagKind {
    pub(super) fn parse(kind: &str) -> Option<Self> {
        match kind {
            "groups" => Some(Self::Groups),
            "categories" => Some(Self::Categories),
            _ => None,
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Groups => "groups",
            Self::Categories => "categories",
        }
    }

    /// The tags' type (`groupTags()`, `categoryTags()`).
    pub(super) fn tag_type(self, playlist: &CombinedPlaylist) -> String {
        match self {
            Self::Groups => playlist.uuid.clone(),
            Self::Categories => format!("{}-category", playlist.uuid),
        }
    }
}

/// A tag's row.
struct Tag {
    id: i64,
    name: String,
    order: i64,
}

/// The tab's tags, paged, searched and sorted in memory (a playlist has few).
pub(super) async fn table(playlist: &CombinedPlaylist, kind: TagKind, query: &TableQuery) -> laravel::Result<Table> {
    let items = tags_of(playlist.id, &kind.tag_type(playlist))
        .await?
        .into_iter()
        .map(|(id, name, order)| Tag {
            id,
            name: name.unwrap_or_default(),
            order: order.unwrap_or_default(),
        })
        .collect();
    let (tags, sort, pagination) = Listing {
        items,
        searchable: |tag: &Tag| tag.name.clone(),
        sort_key: |tag: &Tag, column: &str| match column {
            "name" => Some(SortKey::Text(tag.name.to_lowercase())),
            _ => Some(SortKey::Number(tag.order as f64)),
        },
    }
    .query(query, &["name"]);
    let base = format!("{}/{}/tags/{}", KIND.path(), playlist.id, kind.slug());
    let rows = tags
        .into_iter()
        .map(|tag| Row::new(tag.id.to_string()).cell("name", tag.name))
        .collect();
    let (create, created) = match kind {
        TagKind::Groups => ("New group", "Group"),
        TagKind::Categories => ("New category", "Category"),
    };
    Ok(Table {
        active_tab: Some(kind.slug().to_owned()),
        tabs: Vec::new(),
        columns: vec![Column::text_input("name", "Name", format!("{base}/{{key}}")).sortable()],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post("create", create, base.clone())
                .icon(Icon::Plus)
                .variant(Variant::Default)
                .confirm(created, None, "Create")
                .field(Field::text("name", "Name"))
                .rules_from::<TagForm>(),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", base).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans(
            match kind {
                TagKind::Groups => "No groups",
                TagKind::Categories => "No categories",
            },
            &[],
        ),
    }
    .offer_every_row_action())
}

/// The tag count of a tab's badge.
pub(super) async fn count(playlist: &CombinedPlaylist, kind: TagKind) -> laravel::Result<i64> {
    Ok(tags_of(playlist.id, &kind.tag_type(playlist)).await?.len() as i64)
}

#[laravel::input]
#[validate(authenticated)]
pub struct TagForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<String>,
}

async fn find(user: &User, id: i64, kind: &str) -> laravel::Result<(CombinedPlaylist, TagKind)> {
    let kind = TagKind::parse(kind).or_abort(404)?;
    Ok((combined::find(KIND, user, id).await?, kind))
}

/// The playlist's tag of this kind, else a 404.
async fn owned_tag(playlist: &CombinedPlaylist, kind: TagKind, tag_id: i64) -> laravel::Result<i64> {
    let owned = tags_of(playlist.id, &kind.tag_type(playlist))
        .await?
        .iter()
        .any(|(id, _, _)| *id == tag_id);
    laravel::abort_if(!owned, 404)?;
    Ok(tag_id)
}

/// "New group" (`CreateAction`): a tag of the playlist's type, attached to it.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    Valid(input): Valid<TagForm>,
) -> laravel::Result<Redirect> {
    let (playlist, kind) = find(&user, id, &kind).await?;
    let Sometimes::Present(name) = input.name else {
        return Ok(Redirect::back());
    };
    let tag = create_tag(&name, &kind.tag_type(&playlist)).await?;
    attach_tag(playlist.id, tag).await?;
    // Both relation managers say "Group created" (`successNotification()`)
    toast(
        "success",
        "Group created",
        Some(&lang::trans(
            "You can now assign channels to this group from the Channels tab.",
            &[],
        )),
    )?;
    Ok(Redirect::back())
}

/// The drag sort (`reorderable('order_column')`): the playlist's tags of the kind renumbered
/// `1..N`, as Filament's reorder did.
pub async fn reorder(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    Valid(input): Valid<Reorder>,
) -> laravel::Result<Redirect> {
    let (playlist, kind) = find(&user, id, &kind).await?;
    let all: Vec<i64> = tags_of(playlist.id, &kind.tag_type(&playlist))
        .await?
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    let dragged: Vec<i64> = input.keys().into_iter().filter(|key| all.contains(key)).collect();
    list::reorder("tags", "order_column", all, &dragged).await?;
    Ok(Redirect::back())
}

/// The name cell (`TextInputColumn`).
pub async fn rename(
    Authenticated(user): Authenticated<User>,
    Params((id, kind, tag)): Params<(i64, String, i64)>,
    Valid(input): Valid<TagForm>,
) -> laravel::Result<Redirect> {
    let (playlist, kind) = find(&user, id, &kind).await?;
    let tag = owned_tag(&playlist, kind, tag).await?;
    if let Sometimes::Present(name) = input.name {
        rename_tag(tag, &name).await?;
    }
    Ok(Redirect::back())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params((id, kind, tag)): Params<(i64, String, i64)>,
) -> laravel::Result<Redirect> {
    let (playlist, kind) = find(&user, id, &kind).await?;
    let tag = owned_tag(&playlist, kind, tag).await?;
    delete_tags(vec![tag]).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Params((id, kind)): Params<(i64, String)>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let (playlist, kind) = find(&user, id, &kind).await?;
    let owned: Vec<i64> = tags_of(playlist.id, &kind.tag_type(&playlist))
        .await?
        .into_iter()
        .map(|(id, _, _)| id)
        .filter(|id| input.keys.contains(&id.to_string()))
        .collect();
    delete_tags(owned).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The tags deleted; their links to the playlist and its items cascade.
async fn delete_tags(ids: Vec<i64>) -> laravel::Result<()> {
    db::table("tags").filter(col("id").is_in(ids)).delete().await?;
    Ok(())
}
