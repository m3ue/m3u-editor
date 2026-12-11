//! The Categories actions (`App\Panel\Categories\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::models::Category;

/// `UpdateCategories`: the categories and whether to enable or disable them.
#[laravel::input]
#[validate(anyone)]
struct Update {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, Boolean)]
    enabled: bool,
}

/// `categories/update` (`UpdateCategories`): enabled or disabled where it differs, 100 ids at
/// a time.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    call.owned(
        Category::query(),
        Category::id,
        Category::user_id,
        &input.ids,
        "Category not found.",
    )
    .await?;
    let updated = crate::playlist::categories::set_enabled(&input.ids, input.enabled, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// `FindReplaceCategories`: what to replace, and in which categories.
#[laravel::input]
#[validate(anyone)]
struct FindReplace {
    #[serde(default)]
    #[validate(Boolean)]
    use_regex: bool,
    #[validate(required)]
    find_replace: String,
    #[serde(default)]
    replace_with: Option<String>,
    #[validate(min_items(1), distinct)]
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
}

/// `categories/find-replace` (`FindReplaceCategories`): queues the replace once its scope is
/// the user's.
pub(super) async fn find_replace(call: &Call<'_>) -> laravel::Result<Response> {
    let input: FindReplace = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

/// `ResetCategoryFindReplace`: the categories whose names go back to the imported ones.
#[laravel::input]
#[validate(anyone)]
struct Reset {
    #[validate(min_items(1), distinct)]
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
}

/// `categories/find-replace-reset` (`ResetCategoryFindReplace`): queues the reset once its
/// scope is the user's.
pub(super) async fn find_replace_reset(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Reset = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

async fn scope(call: &Call<'_>, ids: Option<&[i64]>, all: bool, playlist_id: Option<i64>) -> laravel::Result<()> {
    call.scope(
        Category::query(),
        Category::id,
        Category::user_id,
        (ids, all, playlist_id),
        "Category not found.",
    )
    .await
}
