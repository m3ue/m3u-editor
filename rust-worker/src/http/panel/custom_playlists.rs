//! The custom playlist actions other resources share (`App\Panel\CustomPlaylists\...`).

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::groups::groups;
use super::{Call, request_job};
use crate::custom_playlist::{items, processing};
use crate::http::response::php_json;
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
    playlist(call, input.playlist).await?;
    owned_items(call, &input.r#type, &input.ids).await?;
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
    playlist(call, input.playlist).await?;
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

/// The custom playlist, once it's the user's.
async fn playlist(call: &Call<'_>, id: i64) -> laravel::Result<OutputCustomPlaylist> {
    Ok(call
        .authorized(
            OutputCustomPlaylist::query(),
            &[id],
            CustomPlaylistPolicy::update,
            "CustomPlaylist not found.",
        )
        .await?
        .remove(0))
}

/// `owned()` for the custom playlist's items: series, or channels (live or VOD).
async fn owned_items(call: &Call<'_>, kind: &str, ids: &[i64]) -> laravel::Result<()> {
    if kind == "series" {
        call.owned(Series::query(), Series::id, Series::user_id, ids, "Series not found.")
            .await
    } else {
        let channels = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
        call.owned(channels, Channel::id, Channel::user_id, ids, "Channel not found.")
            .await
    }
}

/// `DetachFromCustomPlaylist` and `DetachSelectedFromCustomPlaylist`: the items, their kind
/// and the custom playlist.
#[laravel::input]
#[validate(anyone)]
struct Detach {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, one_of("channel", "vod", "series"))]
    r#type: String,
    playlist: i64,
}

/// `custom-playlists/detach` (`DetachFromCustomPlaylist`): takes the items out of the custom
/// playlist and off its groups (or categories) now.
pub(super) async fn detach(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Detach = call.input().await?;
    let playlist = playlist(call, input.playlist).await?;
    owned_items(call, &input.r#type, &input.ids).await?;
    let series = input.r#type == "series";

    // `$playlist->groupTags()` / `categoryTags()`: the tags the playlist carries of its type
    let tag_type = if series {
        format!("{}-category", playlist.uuid)
    } else {
        playlist.uuid.clone()
    };
    let tag_ids: Vec<i64> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_type").eq("App\\Models\\CustomPlaylist"))
        .filter(col("taggables.taggable_id").eq(playlist.id))
        .filter(col("tags.type").eq(tag_type))
        .pluck::<i64>("tags.id")
        .await?;
    let detached = items::detach(playlist.id, &input.r#type, &input.ids, &tag_ids).await?;
    Ok(php_json(200, &json!({ "detached": detached })))
}

/// `custom-playlists/detach-items` (`DetachSelectedFromCustomPlaylist`): queues the detach
/// once the custom playlist and the items are the user's.
pub(super) async fn detach_items(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Detach = call.input().await?;
    playlist(call, input.playlist).await?;
    owned_items(call, &input.r#type, &input.ids).await?;
    call.queue().await
}

/// `RecountCustomPlaylist`: the channels and the first number.
#[laravel::input]
#[validate(anyone)]
struct Recount {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    playlist: i64,
    start: i64,
}

/// `custom-playlists/recount` (`RecountCustomPlaylist`): numbers the channels inside the
/// custom playlist only.
pub(super) async fn recount(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Recount = call.input().await?;
    let playlist = playlist(call, input.playlist).await?;
    owned_items(call, "channel", &input.ids).await?;
    processing::recount(playlist.id, &input.ids, input.start).await?;
    request_job("plex_dvr_sync", json!({ "trigger": "custom_playlist_recount" })).await?;
    Ok(php_json(200, &json!({ "recounted": input.ids.len() })))
}

/// `SortCustomPlaylist`: the channels and how to order them.
#[laravel::input]
#[validate(anyone)]
struct Sort {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    playlist: i64,
    #[validate(required, one_of("title", "name", "stream_id", "channel"))]
    column: String,
    #[validate(required, one_of("ASC", "DESC"))]
    sort: String,
}

/// `custom-playlists/sort` (`SortCustomPlaylist`): orders the channels inside the custom
/// playlist only.
pub(super) async fn sort(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Sort = call.input().await?;
    let playlist = playlist(call, input.playlist).await?;
    owned_items(call, "channel", &input.ids).await?;
    processing::sort_alpha(playlist.id, &input.ids, &input.sort, &input.column).await?;
    Ok(php_json(200, &json!({ "sorted": input.ids.len() })))
}

/// `DuplicateCustomPlaylist`: the custom playlist and the copy's name.
#[laravel::input]
#[validate(anyone)]
struct Duplicate {
    playlist: i64,
    #[validate(required)]
    name: String,
}

/// `custom-playlists/duplicate` (`DuplicateCustomPlaylist`): queues the copy once the custom
/// playlist is the user's.
pub(super) async fn duplicate(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Duplicate = call.input().await?;
    let playlist = playlist(call, input.playlist).await?;
    crate::jobs::DuplicateCustomPlaylist {
        options: crate::custom_playlist::duplicate::Options {
            custom_playlist_id: playlist.id,
            name: Some(input.name),
        },
    }
    .dispatch()
    .await?;
    Ok(php_json(200, &json!({ "queued": true })))
}
