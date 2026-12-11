//! The merged group and category actions (`App\Panel\Merged\...`).

use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::json;

use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::models::{Category, CategoryPolicy, GroupPolicy};
use crate::playlist::groups::groups;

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
    let count = crate::playlist::groups::merge_children(&merged, &input.children, input.detach_missing, now).await?;
    Ok((count, merged.name))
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
    let count =
        crate::playlist::categories::merge_children(&merged, &input.children, input.detach_missing, now).await?;
    Ok((count, merged.name))
}
