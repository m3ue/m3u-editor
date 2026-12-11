//! Merge Same ID and Merge Series, and their unmerges (`App\Panel\Merges\...`).

use laravel::prelude::*;
use serde_json::Value;

use super::{Boolean, Call, PhpArray};
use crate::models::{Group, GroupPolicy, Playlist, PlaylistPolicy};

/// `MergeItems`: the merge form's checked fields (the rest go to the job as they are).
#[laravel::input]
#[validate(anyone)]
struct Merge {
    #[validate(required, one_of("live", "vod", "series"))]
    content_type: String,
    playlist_id: i64,
    group_id: Option<i64>,
    #[serde(default)]
    #[validate(PhpArray)]
    failover_playlists: Option<Value>,
}

/// `UnmergeItems`: what to unmerge.
#[laravel::input]
#[validate(anyone)]
struct Unmerge {
    #[validate(required, one_of("live", "vod", "series"))]
    content_type: String,
    playlist_id: Option<i64>,
    group_id: Option<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    reactivate_channels: bool,
}

/// `merges/merge` (`MergeItems`): queues the merge once its playlist (and group) are the user's.
pub(super) async fn merge(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Merge = call.input().await?;
    authorize(call, Some(input.playlist_id), input.group_id).await?;
    call.queue().await
}

/// `merges/unmerge` (`UnmergeItems`): queues the unmerge once its playlist or group is the
/// user's.
pub(super) async fn unmerge(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Unmerge = call.input().await?;
    authorize(call, input.playlist_id, input.group_id).await?;
    call.queue().await
}

async fn authorize(call: &Call<'_>, playlist_id: Option<i64>, group_id: Option<i64>) -> laravel::Result<()> {
    if let Some(id) = playlist_id {
        call.authorized(Playlist::query(), &[id], PlaylistPolicy::update, "Playlist not found.")
            .await?;
    }
    if let Some(id) = group_id {
        let groups = Group::query().filter(Group::deleted_at.is_null());
        call.authorized(groups, &[id], GroupPolicy::update, "Group not found.")
            .await?;
    }
    Ok(())
}
