//! The Groups and VOD Groups actions (`App\Panel\Groups\...`).

use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Boolean, Call, Size, hand_back};
use crate::http::response::php_json;
use crate::models::{Group, GroupPolicy};
use crate::playlist::groups::{self as group_actions, groups};

/// `PanelAction::authorized($user, $input, Group::class)`.
async fn authorized(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<Group>> {
    call.authorized(groups(), ids, GroupPolicy::update, "Group not found.")
        .await
}

/// `UpdateGroups`: a selection and the one column to set on it.
#[laravel::input]
#[validate(anyone)]
struct Update {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, nested, allowed_keys("enabled", "stream_profile_id"), Size(1))]
    values: Columns,
}

/// `UpdateGroups::COLUMNS`.
#[laravel::input]
#[validate(anyone)]
struct Columns {
    #[validate(Boolean)]
    enabled: Sometimes<bool>,
    stream_profile_id: Sometimes<Option<i64>>,
}

/// `groups/update` (`UpdateGroups`): sets one column where it differs, 100 ids at a time;
/// enabling or disabling a live group resyncs the Plex DVR.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    call.owned(groups(), Group::id, Group::user_id, &input.ids, "Group not found.")
        .await?;
    let now = call.fresh_timestamp();
    let updated = match (input.values.enabled, input.values.stream_profile_id) {
        (Sometimes::Present(enabled), _) => group_actions::set_enabled(&input.ids, enabled, now).await?,
        (_, Sometimes::Present(profile)) => group_actions::set_stream_profile(&input.ids, profile, now).await?,
        _ => return Err(hand_back()),
    };
    Ok(php_json(200, &json!({ "updated": updated })))
}

/// `SetGroupChannelsEnabled`: the groups and whether to enable or disable their channels.
#[laravel::input]
#[validate(anyone)]
struct ChannelsEnabled {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, Boolean)]
    enabled: bool,
}

/// `groups/channels-enabled` (`SetGroupChannelsEnabled`, `GroupChannelStateService`): every
/// channel of each group (a merged group's through its children) enabled or disabled; freshly
/// enabled live channels follow the rest of their playlist's enabled lineup, and live groups
/// resync the Plex DVR once.
pub(super) async fn channels_enabled(call: &Call<'_>) -> laravel::Result<Response> {
    let input: ChannelsEnabled = call.input().await?;
    let selected = authorized(call, &input.ids).await?;
    group_actions::set_channels_enabled(&selected, input.enabled, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "groups": selected.len() })))
}

/// `RecountGroups`: the groups, the first number, and whether to number only enabled channels.
#[laravel::input]
#[validate(anyone)]
struct Recount {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required)]
    start: i64,
    #[serde(default)]
    #[validate(Boolean)]
    active_only: bool,
}

/// `groups/recount` (`RecountGroups`, `SortService::bulkRecountGroupsByOrder()`): the groups in
/// sort order, then name (case-insensitively), then id, each group's channels numbered by sort
/// after the previous group's.
pub(super) async fn recount(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Recount = call.input().await?;
    let selected = authorized(call, &input.ids).await?;
    let count = selected.len();
    group_actions::recount(selected, input.start, input.active_only).await?;
    Ok(php_json(200, &json!({ "groups": count })))
}

/// `SortGroups`: the groups, the column and the direction.
#[laravel::input]
#[validate(anyone)]
struct Sort {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, one_of("title", "name", "stream_id", "channel", "release_date"))]
    column: String,
    #[validate(required, one_of("ASC", "DESC"))]
    sort: String,
}

/// `groups/sort` (`SortGroups`): each group's channels sorted.
pub(super) async fn sort(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Sort = call.input().await?;
    let selected = authorized(call, &input.ids).await?;
    let sorted = group_actions::sort(&selected, &input.sort, &input.column).await?;
    Ok(php_json(200, &json!({ "sorted": sorted })))
}

/// `FindReplaceGroups`: what to replace, and in which groups.
#[laravel::input]
#[validate(anyone)]
struct FindReplace {
    #[validate(required, one_of("live", "vod"))]
    r#type: String,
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

/// `groups/find-replace` (`FindReplaceGroups`): queues the replace once its scope is the
/// user's.
pub(super) async fn find_replace(call: &Call<'_>) -> laravel::Result<Response> {
    let input: FindReplace = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

/// `ResetGroupFindReplace`: the groups whose names go back to the imported ones.
#[laravel::input]
#[validate(anyone)]
struct Reset {
    #[validate(required, one_of("live", "vod"))]
    r#type: String,
    #[validate(min_items(1), distinct)]
    ids: Option<Vec<i64>>,
    #[serde(default)]
    #[validate(Boolean)]
    all_playlists: bool,
    playlist_id: Option<i64>,
}

/// `groups/find-replace-reset` (`ResetGroupFindReplace`): queues the reset once its scope is
/// the user's.
pub(super) async fn find_replace_reset(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Reset = call.input().await?;
    scope(call, input.ids.as_deref(), input.all_playlists, input.playlist_id).await?;
    call.queue().await
}

async fn scope(call: &Call<'_>, ids: Option<&[i64]>, all: bool, playlist_id: Option<i64>) -> laravel::Result<()> {
    call.scope(
        groups(),
        Group::id,
        Group::user_id,
        (ids, all, playlist_id),
        "Group not found.",
    )
    .await
}
