//! What the Groups and VOD Groups pages do to groups and their channels (`App\Panel\Groups\...`
//! and `GroupResource`'s helpers), shared by the panel API and the UI.

use std::cmp::Ordering;

use laravel::db::{Builder, Values};
use laravel::numeric::Decimal;
use laravel::time::Timestamp;

use crate::models::{Channel, Group};
use crate::playlist::rules;

/// `Group::query()`: the groups, without soft-deleted ones.
pub fn groups() -> Builder<Group> {
    Group::query().filter(Group::deleted_at.is_null())
}

/// `Channel::query()`: the channels, without AIOStreams failover clones.
fn channels() -> Builder<Channel> {
    Channel::query().filter(Channel::is_aio_failover_clone.eq(false))
}

/// What a group save changed, for [`updated`].
#[derive(Default)]
pub struct Changes {
    /// The new name, when it changed.
    pub name: Option<Option<String>>,
    pub aed_profile: bool,
}

/// `Group::updated` (`AppServiceProvider`): a renamed group's channels carry its new name, and a
/// new AED profile, which its channels without their own inherit, clears the cached guides that
/// build its programmes.
pub async fn updated(group: &Group, changes: Changes, now: Timestamp) -> laravel::Result<()> {
    if let Some(name) = changes.name {
        channels()
            .filter(Channel::group_id.eq(group.id))
            .update_values(Values::new().set("group", name).set("updated_at", now))
            .await?;
    }
    if changes.aed_profile
        && let Some(playlist_id) = group.playlist_id
    {
        crate::playlist::output::epg::clear_cache_for_group(group.id, playlist_id).await?;
    }
    Ok(())
}

/// Whether any of the groups is a live one.
async fn any_live(ids: &[i64]) -> laravel::Result<bool> {
    Ok(groups()
        .filter(Group::id.is_in(ids.iter().copied()) & Group::kind.eq("live"))
        .count()
        .await?
        > 0)
}

/// `UpdateGroups` with `enabled`: set where it differs, 100 ids at a time; a live group's
/// change resyncs the Plex DVR. How many changed.
pub async fn set_enabled(ids: &[i64], enabled: bool, now: Timestamp) -> laravel::Result<u64> {
    let mut updated = 0;
    for chunk in ids.chunks(100) {
        updated += groups()
            .filter(Group::id.is_in(chunk.iter().copied()))
            .filter(Group::enabled.ne(enabled) | Group::enabled.is_null())
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
            .await?;
    }
    if any_live(ids).await? {
        let trigger = if enabled {
            "group_bulk_enable_groups"
        } else {
            "group_bulk_disable_groups"
        };
        crate::jobs::SyncPlexDvr::queue_if_configured(None, trigger).await?;
    }
    Ok(updated)
}

/// `UpdateGroups` with `stream_profile_id`: set where it differs, 100 ids at a time.
pub async fn set_stream_profile(ids: &[i64], profile: Option<i64>, now: Timestamp) -> laravel::Result<u64> {
    let mut updated = 0;
    for chunk in ids.chunks(100) {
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
    Ok(updated)
}

/// `SetGroupChannelsEnabled` (`GroupChannelStateService`): every channel of each group (a merged
/// group's through its children) enabled or disabled; freshly enabled live channels follow the
/// rest of their playlist's enabled lineup, and live groups resync the Plex DVR once.
pub async fn set_channels_enabled(selected: &[Group], enabled: bool, now: Timestamp) -> laravel::Result<()> {
    for group in selected {
        let members = if group.is_merged {
            let children: Vec<i64> = groups().filter(Group::parent_id.eq(group.id)).pluck(Group::id).await?;
            channels().filter(Channel::group_id.is_in(children))
        } else {
            channels().filter(Channel::group_id.eq(group.id))
        };
        members
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
            .await?;
        if !enabled || group.kind.as_deref() != Some("live") || group.is_merged {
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
        let state = if enabled { "enable" } else { "disable" };
        crate::jobs::SyncPlexDvr::queue_if_configured(None, &format!("{scope}{state}")).await?;
    }
    Ok(())
}

/// `RecountGroups` (`SortService::bulkRecountGroupsByOrder()`): the groups in sort order, then
/// name (case-insensitively), then id, each group's channels numbered by sort after the
/// previous group's.
pub async fn recount(mut selected: Vec<Group>, start: i64, active_only: bool) -> laravel::Result<()> {
    let sort_order = |group: &Group| decimal(&group.sort_order);
    selected.sort_by(|first, second| {
        sort_order(first)
            .partial_cmp(&sort_order(second))
            .unwrap_or(Ordering::Equal)
            .then_with(|| strcasecmp(first.name.as_deref(), second.name.as_deref()))
            .then_with(|| first.id.cmp(&second.id))
    });
    let mut start = start.max(1);
    for group in &selected {
        let mut members = channels().filter(Channel::group_id.eq(group.id));
        if active_only {
            members = members.filter(Channel::enabled.eq(true));
        }
        let count = members.count().await? as i64;
        if count == 0 {
            continue;
        }
        rules::recount_group_channels(group.id, start, active_only).await?;
        start += count;
    }
    Ok(())
}

/// `(float) $decimal`
pub fn decimal(value: &Decimal) -> f64 {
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

/// `SortGroups`: each group's channels sorted by `column` (`title`, `name`, `stream_id`,
/// `channel` or `release_date`) in `direction` (`ASC` or `DESC`).
pub async fn sort(selected: &[Group], direction: &str, column: &str) -> laravel::Result<Vec<i64>> {
    let mut sorted = Vec::with_capacity(selected.len());
    for group in selected {
        rules::sort_group(group.id, direction, column).await?;
        sorted.push(group.id);
    }
    Ok(sorted)
}

/// `MoveChannels`: the channels among `ids` on `playlist_id` join `group`, 100 ids at a time,
/// only those not already in it changing. How many moved.
pub async fn move_channels(ids: &[i64], playlist_id: i64, group: &Group, now: Timestamp) -> laravel::Result<u64> {
    let name = group.name.clone().unwrap_or_default();
    let mut moved = 0;
    for chunk in ids.chunks(crate::playlist::channels::UPDATE_BATCH) {
        moved += channels()
            .filter(
                Channel::id.is_in(chunk.iter().copied())
                    & Channel::playlist_id.eq(playlist_id)
                    & (Channel::group_id.is_distinct_from(group.id) | Channel::group.is_distinct_from(name.clone())),
            )
            .update_values(
                Values::new()
                    .set("group", group.name.clone())
                    .set("group_id", group.id)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(moved)
}

/// `GroupResource::moveChannels()`: every channel of the groups on the target's playlist moves
/// into it. The groups of another playlist are skipped, and returned for the warning.
pub async fn move_group_channels(sources: &[Group], target: &Group, now: Timestamp) -> laravel::Result<Vec<Group>> {
    let (same, other): (Vec<&Group>, Vec<&Group>) = sources
        .iter()
        .partition(|group| group.playlist_id == target.playlist_id);
    let ids: Vec<i64> = Channel::query()
        .filter(Channel::group_id.is_in(same.iter().map(|group| group.id)))
        .pluck(Channel::id)
        .await?;
    if let (false, Some(playlist_id)) = (ids.is_empty(), target.playlist_id) {
        move_channels(&ids, playlist_id, target, now).await?;
    }
    Ok(other.into_iter().cloned().collect())
}

/// `GroupResource::setStreamProfile()`: the profile on the groups' live (or VOD) channels
/// (only those without one unless `overwrite`), and saved on the groups for channels added
/// later when `apply_to_new`. How many channels changed.
pub async fn assign_stream_profile(
    ids: &[i64],
    profile: Option<i64>,
    overwrite: bool,
    apply_to_new: bool,
    vod: bool,
    now: Timestamp,
) -> laravel::Result<u64> {
    let profile = profile.filter(|id| *id != 0);
    let channel_ids: Vec<i64> = Channel::query()
        .filter(Channel::group_id.is_in(ids.iter().copied()) & Channel::is_vod.eq(vod))
        .pluck(Channel::id)
        .await?;
    let mut updated = 0;
    for chunk in channel_ids.chunks(100) {
        let mut query = channels().filter(Channel::id.is_in(chunk.iter().copied()));
        if !overwrite {
            query = query.filter(Channel::stream_profile_id.is_null());
        }
        updated += query
            .update_values(Values::new().set("stream_profile_id", profile).set("updated_at", now))
            .await?;
    }
    if apply_to_new {
        set_stream_profile(ids, profile, now).await?;
    }
    Ok(updated)
}

/// `SyncMergedChildren` for a merged group: its eligible children (non-merged, of its user,
/// playlist and type) merged in, releasing the rest with `detach_missing`. How many it merges.
pub async fn merge_children(
    merged: &Group,
    children: &[i64],
    detach_missing: bool,
    now: Timestamp,
) -> laravel::Result<i64> {
    if !merged.is_merged {
        return Ok(0);
    }

    // PHP's `where(column, null)` matches nothing, so a record without an owner, playlist or
    // type has no eligible children
    let eligible: Vec<i64> = match (merged.user_id, merged.playlist_id, &merged.kind) {
        (Some(user_id), Some(playlist_id), Some(kind)) => {
            groups()
                .filter(Group::is_merged.eq(false))
                .filter(Group::user_id.eq(user_id) & Group::playlist_id.eq(playlist_id))
                .filter(Group::kind.eq(kind.as_str()))
                .filter(Group::id.is_in(children.iter().copied()))
                .pluck(Group::id)
                .await?
        }
        _ => Vec::new(),
    };

    if detach_missing {
        let mut current = groups().filter(Group::parent_id.eq(merged.id));
        if !eligible.is_empty() {
            current = current.filter(Group::id.is_not_in(eligible.iter().copied()));
        }
        current
            .update_values(Values::new().set("parent_id", None::<i64>).set("updated_at", now))
            .await?;
    }
    if !eligible.is_empty() {
        groups()
            .filter(Group::id.is_in(eligible.iter().copied()))
            .update_values(Values::new().set("parent_id", merged.id).set("updated_at", now))
            .await?;
    }

    Ok(groups().filter(Group::parent_id.eq(merged.id)).count().await? as i64)
}
