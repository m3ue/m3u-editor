//! The custom playlist actions other resources share (`App\Panel\CustomPlaylists\...`).

use laravel::prelude::*;
use laravel::validation::Sometimes;

use super::Call;
use super::groups::groups;
use crate::models::{Category, Channel, CustomPlaylistPolicy, Group, OutputCustomPlaylist, Series};

/// `AddToCustomPlaylist`: the items, their kind, the custom playlist and the group they join.
#[laravel::input]
#[validate(anyone)]
struct AddItems {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, one_of("channel", "vod", "series"))]
    r#type: String,
    playlist: i64,
    #[validate(one_of("select", "create", "original"))]
    mode: Sometimes<String>,
    #[validate(string)]
    category: Sometimes<Option<String>>,
    #[validate(string)]
    new_category: Sometimes<Option<String>>,
}

/// `custom-playlists/add-items` (`AddToCustomPlaylist`): queues the add once the custom
/// playlist and the items are the user's.
pub(super) async fn add_items(call: &Call<'_>) -> laravel::Result<Response> {
    let input: AddItems = call.input().await?;
    call.authorized(
        OutputCustomPlaylist::query(),
        &[input.playlist],
        CustomPlaylistPolicy::update,
        "CustomPlaylist not found.",
    )
    .await?;
    if input.r#type == "series" {
        call.owned(
            Series::query(),
            Series::id,
            Series::user_id,
            &input.ids,
            "Series not found.",
        )
        .await?;
    } else {
        let channels = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
        call.owned(
            channels,
            Channel::id,
            Channel::user_id,
            &input.ids,
            "Channel not found.",
        )
        .await?;
    }
    call.queue().await
}

/// `AddGroupsToCustomPlaylist`: the groups or categories, their kind, the custom playlist and
/// the group their items join.
#[laravel::input]
#[validate(anyone)]
struct AddGroups {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, one_of("channel", "vod", "series"))]
    r#type: String,
    playlist: i64,
    #[validate(one_of("select", "create", "original"))]
    mode: Sometimes<String>,
    #[validate(string)]
    category: Sometimes<Option<String>>,
    #[validate(string)]
    new_category: Sometimes<Option<String>>,
}

/// `custom-playlists/add-groups` (`AddGroupsToCustomPlaylist`): queues the add once the
/// custom playlist and the groups (or series categories) are the user's.
pub(super) async fn add_groups(call: &Call<'_>) -> laravel::Result<Response> {
    let input: AddGroups = call.input().await?;
    call.authorized(
        OutputCustomPlaylist::query(),
        &[input.playlist],
        CustomPlaylistPolicy::update,
        "CustomPlaylist not found.",
    )
    .await?;
    if input.r#type == "series" {
        call.owned(
            Category::query(),
            Category::id,
            Category::user_id,
            &input.ids,
            "Category not found.",
        )
        .await?;
    } else {
        call.owned(groups(), Group::id, Group::user_id, &input.ids, "Group not found.")
            .await?;
    }
    call.queue().await
}
