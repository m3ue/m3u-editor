//! The merged group and category actions (`App\Panel\Merged\...`).

use laravel::db::Values;
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::json;

use crate::playlist::groups::groups;
use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::models::{Category, CategoryPolicy, Group, GroupPolicy};

/// `SyncMergedChildren`: the merged group or category, and the records to merge into it.
#[laravel::input]
#[validate(anyone)]
struct Children {
    #[validate(required, one_of("group", "category"))]
    kind: String,
    merged_id: i64,
    #[validate(distinct)]
    children: Vec<i64>,
    #[serde(default = "yes")]
    #[validate(Boolean)]
    detach_missing: bool,
}

fn yes() -> bool {
    true
}

/// `merged/children` (`SyncMergedChildren`): merges the eligible children in (non-merged, the
/// merged record's user, playlist and group type), releasing the rest with `detach_missing`.
pub(super) async fn children(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Children = call.input().await?;
    let now = call.fresh_timestamp();
    let (count, name) = if input.kind == "group" {
        group_children(call, &input, now).await?
    } else {
        category_children(call, &input, now).await?
    };
    Ok(php_json(200, &json!({ "count": count, "name": name })))
}

async fn group_children(call: &Call<'_>, input: &Children, now: Timestamp) -> laravel::Result<(i64, Option<String>)> {
    let merged = call
        .authorized(groups(), &[input.merged_id], GroupPolicy::update, "Group not found.")
        .await?
        .remove(0);
    if !merged.is_merged {
        return Ok((0, merged.name));
    }

    // PHP's `where(column, null)` matches nothing, so a record without an owner, playlist or
    // type has no eligible children
    let eligible: Vec<i64> = match (merged.user_id, merged.playlist_id, &merged.kind) {
        (Some(user_id), Some(playlist_id), Some(kind)) => {
            groups()
                .filter(Group::is_merged.eq(false))
                .filter(Group::user_id.eq(user_id) & Group::playlist_id.eq(playlist_id))
                .filter(Group::kind.eq(kind.as_str()))
                .filter(Group::id.is_in(input.children.iter().copied()))
                .pluck(Group::id)
                .await?
        }
        _ => Vec::new(),
    };

    let released = Values::new().set("parent_id", None::<i64>).set("updated_at", now);
    if input.detach_missing {
        let mut current = groups().filter(Group::parent_id.eq(merged.id));
        if !eligible.is_empty() {
            current = current.filter(Group::id.is_not_in(eligible.iter().copied()));
        }
        current.update_values(released).await?;
    }
    if !eligible.is_empty() {
        groups()
            .filter(Group::id.is_in(eligible.iter().copied()))
            .update_values(Values::new().set("parent_id", merged.id).set("updated_at", now))
            .await?;
    }

    let count = groups().filter(Group::parent_id.eq(merged.id)).count().await?;
    Ok((count as i64, merged.name))
}

async fn category_children(
    call: &Call<'_>,
    input: &Children,
    now: Timestamp,
) -> laravel::Result<(i64, Option<String>)> {
    let merged = call
        .authorized(
            Category::query(),
            &[input.merged_id],
            CategoryPolicy::update,
            "Category not found.",
        )
        .await?
        .remove(0);
    if !merged.is_merged {
        return Ok((0, merged.name));
    }

    let eligible: Vec<i64> = match (merged.user_id, merged.playlist_id) {
        (Some(user_id), Some(playlist_id)) => {
            Category::query()
                .filter(Category::is_merged.eq(false))
                .filter(Category::user_id.eq(user_id) & Category::playlist_id.eq(playlist_id))
                .filter(Category::id.is_in(input.children.iter().copied()))
                .pluck(Category::id)
                .await?
        }
        _ => Vec::new(),
    };

    if input.detach_missing {
        let mut current = Category::query().filter(Category::parent_id.eq(merged.id));
        if !eligible.is_empty() {
            current = current.filter(Category::id.is_not_in(eligible.iter().copied()));
        }
        current
            .update_values(Values::new().set("parent_id", None::<i64>).set("updated_at", now))
            .await?;
    }
    if !eligible.is_empty() {
        Category::query()
            .filter(Category::id.is_in(eligible.iter().copied()))
            .update_values(Values::new().set("parent_id", merged.id).set("updated_at", now))
            .await?;
    }

    let count = Category::query()
        .filter(Category::parent_id.eq(merged.id))
        .count()
        .await?;
    Ok((count as i64, merged.name))
}
