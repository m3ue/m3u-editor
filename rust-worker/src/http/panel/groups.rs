//! The Groups and VOD Groups actions (`App\Panel\Groups\...`).

use std::cmp::Ordering;

use laravel::db::{Builder, Values};
use laravel::numeric::Decimal;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::{Boolean, Call, Size, hand_back, request_job};
use crate::http::response::php_json;
use crate::models::{Channel, Group, GroupPolicy};
use crate::playlist::rules;

/// `Group::query()`: the groups, without soft-deleted ones.
pub(super) fn groups() -> Builder<Group> {
    Group::query().filter(Group::deleted_at.is_null())
}

/// `Channel::query()`: the channels, without AIOStreams failover clones.
fn channels() -> Builder<Channel> {
    Channel::query().filter(Channel::is_aio_failover_clone.eq(false))
}

/// `PanelAction::authorized($user, $input, Group::class)`.
async fn authorized(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<Group>> {
    call.authorized(groups(), ids, GroupPolicy::update, "Group not found.")
        .await
}

/// Whether any of the groups is a live one.
async fn any_live(ids: &[i64]) -> laravel::Result<bool> {
    Ok(groups()
        .filter(Group::id.is_in(ids.iter().copied()) & Group::kind.eq("live"))
        .count()
        .await?
        > 0)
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
    let mut updated = 0;
    match (input.values.enabled, input.values.stream_profile_id) {
        (Sometimes::Present(enabled), _) => {
            for chunk in input.ids.chunks(100) {
                updated += groups()
                    .filter(Group::id.is_in(chunk.iter().copied()))
                    .filter(Group::enabled.ne(enabled) | Group::enabled.is_null())
                    .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
                    .await?;
            }
            if any_live(&input.ids).await? {
                let trigger = if enabled {
                    "group_bulk_enable_groups"
                } else {
                    "group_bulk_disable_groups"
                };
                request_job("plex_dvr_sync", json!({ "trigger": trigger })).await?;
            }
        }
        (_, Sometimes::Present(profile)) => {
            for chunk in input.ids.chunks(100) {
                let differs = match profile {
                    Some(profile) => Group::stream_profile_id.ne(profile) | Group::stream_profile_id.is_null(),
                    None => Group::stream_profile_id.is_not_null(),
                };
                updated += groups()
                    .filter(Group::id.is_in(chunk.iter().copied()))
                    .filter(differs)
                    .update_values(Values::new().set("stream_profile_id", profile).set("updated_at", now))
                    .await?;
            }
        }
        _ => return Err(hand_back()),
    }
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
    let now = call.fresh_timestamp();
    for group in &selected {
        let members = if group.is_merged {
            let children: Vec<i64> = groups().filter(Group::parent_id.eq(group.id)).pluck(Group::id).await?;
            channels().filter(Channel::group_id.is_in(children))
        } else {
            channels().filter(Channel::group_id.eq(group.id))
        };
        members
            .update_values(Values::new().set("enabled", input.enabled).set("updated_at", now))
            .await?;
        if !input.enabled || group.kind.as_deref() != Some("live") || group.is_merged {
            continue;
        }
        let max = match group.playlist_id {
            Some(playlist_id) => channels()
                .filter(
                    Channel::playlist_id.eq(playlist_id) & Channel::group_id.ne(group.id) & Channel::enabled.eq(true),
                )
                .max(Channel::channel)
                .await?
                .flatten()
                .unwrap_or(0),
            None => 0,
        };
        rules::recount_group_channels(group.id, i64::from(max) + 1, false).await?;
    }
    if selected.iter().any(|group| group.kind.as_deref() == Some("live")) {
        let scope = if selected.len() == 1 { "group_" } else { "group_bulk_" };
        let state = if input.enabled { "enable" } else { "disable" };
        request_job("plex_dvr_sync", json!({ "trigger": format!("{scope}{state}") })).await?;
    }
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
    let mut selected = authorized(call, &input.ids).await?;
    let sort_order = |group: &Group| decimal(&group.sort_order);
    selected.sort_by(|first, second| {
        sort_order(first)
            .partial_cmp(&sort_order(second))
            .unwrap_or(Ordering::Equal)
            .then_with(|| strcasecmp(first.name.as_deref(), second.name.as_deref()))
            .then_with(|| first.id.cmp(&second.id))
    });
    let mut start = input.start.max(1);
    for group in &selected {
        let mut members = channels().filter(Channel::group_id.eq(group.id));
        if input.active_only {
            members = members.filter(Channel::enabled.eq(true));
        }
        let count = members.count().await? as i64;
        if count == 0 {
            continue;
        }
        rules::recount_group_channels(group.id, start, input.active_only).await?;
        start += count;
    }
    Ok(php_json(200, &json!({ "groups": selected.len() })))
}

/// `(float) $decimal`
fn decimal(value: &Decimal) -> f64 {
    value.to_string().parse().unwrap_or(0.0)
}

/// PHP's `strcasecmp()`: bytes compared ASCII-lowercased (`null` as `""`).
fn strcasecmp(first: Option<&str>, second: Option<&str>) -> Ordering {
    let lower = |text: Option<&str>| {
        text.unwrap_or("")
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    lower(first).cmp(&lower(second))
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
    let mut sorted = Vec::with_capacity(selected.len());
    for group in selected {
        rules::sort_group(group.id, &input.sort, &input.column).await?;
        sorted.push(group.id);
    }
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
