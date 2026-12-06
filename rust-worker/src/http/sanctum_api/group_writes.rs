//! The token API's group writes: `GroupController::store()`, `update()`, `moveChannels()`
//! and `destroy()`, for the JSON bodies `writes.rs` reads. A save the `Group` model's hooks
//! might refuse, and a delete that would prune a playlist's auto-sync rules, stay the
//! editor's.

use laravel::db::{self, Values, col};
use laravel::numeric::Decimal;
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::super::response::php_json;
use super::writes::{
    Field, all_exist, answer, boolean, fresh_timestamp, integer, numeric, refuse, string, unprocessable,
};
use super::{Call, GroupRow, Refused, group_resource, group_row, not_found};
use crate::models::{Channel, Group};
use crate::playlist::output::{self, Kind};
use crate::support::json as php;

/// `sometimes|string|in:live,vod`.
fn group_type(input: &Map<String, Value>) -> Result<Option<String>, Refused> {
    match input.get("type") {
        None => Ok(None),
        Some(Value::String(text)) if matches!(text.as_str(), "live" | "vod") => Ok(Some(text.clone())),
        Some(_) => refuse(),
    }
}

/// `Group::where('user_id', $user)->find($id)`: the user's group, not trashed.
async fn owned_group(call: &Call<'_>, id: i64) -> laravel::Result<Option<GroupRow>> {
    Ok(group_row(id).await?.filter(|row| row.user_id == Some(call.user_id)))
}

fn group_not_found() -> Response {
    not_found("Group not found")
}

/// The `type` a group compares by (`$group->type ?? 'live'`).
fn effective_type(row: &GroupRow) -> &str {
    row.kind.as_deref().unwrap_or("live")
}

/// `GroupController::store()`.
pub(super) async fn group_store(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, group_store_response(call).await)
}

async fn group_store_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = call.input.all();
    let Some(Some(name)) = string(input, "name", 255)? else {
        return refuse();
    };
    let name_internal = string(input, "name_internal", 255)?;
    let playlist_uuid = match string(input, "playlist_uuid", usize::MAX)? {
        Some(Some(uuid)) => Some(uuid),
        None => None,
        Some(None) => return refuse(),
    };
    let playlist_id = match integer(input, "playlist_id", i64::MIN, i64::MAX)? {
        Some(Some(id)) => Some(id),
        None => None,
        Some(None) => return refuse(),
    };
    if playlist_id.is_none() && playlist_uuid.is_none() {
        return refuse();
    }
    let kind = group_type(input)?;
    let sort_order = match numeric(input, "sort_order")? {
        Some(Some(sort_order)) => Some(sort_order),
        _ => None,
    };
    let enabled = boolean(input, "enabled")?;
    if let Some(id) = playlist_id {
        all_exist("playlists", &[id], call.user_id).await?;
    }

    // `resolvePlaylistId()`
    let playlist_id = match (playlist_id, &playlist_uuid) {
        (Some(id), _) => Some(id),
        (None, Some(uuid)) => match output::resolve(uuid).await? {
            // Another kind's id would be stored as a standard playlist's
            Some(playlist) if playlist.kind != Kind::Standard => return refuse(),
            Some(playlist) if playlist.user_id == call.user_id => Some(playlist.id),
            _ => None,
        },
        (None, None) => None,
    };
    let Some(playlist_id) = playlist_id else {
        return Ok(unprocessable(
            "Playlist not found or you do not have permission to use it",
        ));
    };

    let name_internal = match name_internal {
        Some(value) => value,
        None => Some(name.clone()),
    };
    let kind = kind.unwrap_or_else(|| "live".into());
    let enabled = enabled.unwrap_or(true);
    let now = fresh_timestamp(call);
    let stored_sort_order = sort_order
        .as_ref()
        .map_or(Some(Decimal::from(9999)), |(_, text)| text.parse::<Decimal>().ok());
    let id = db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("name_internal", name_internal)
                .set("user_id", call.user_id)
                .set("playlist_id", playlist_id)
                .set("type", kind)
                .set("sort_order", stored_sort_order)
                .set("enabled", enabled)
                .set("custom", true)
                .set("new", true)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await?;

    let Some(row) = group_row(id).await? else {
        return refuse();
    };
    let mut group = group_resource(row).await?;
    // The attribute as assigned, not as the decimal column reads back
    group.insert(
        "sort_order".into(),
        sort_order.map_or(json!(9999), |(number, _)| Value::Number(number)),
    );
    Ok(php_json(
        201,
        &json!({ "success": true, "message": "Group created successfully", "data": group }),
    ))
}

/// `GroupController::update()`.
pub(super) async fn group_update(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, group_update_response(call, id).await)
}

async fn group_update_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let Some(row) = owned_group(call, id).await? else {
        return Ok(group_not_found());
    };
    let input = call.input.all();
    let name: Field<String> = string(input, "name", 255)?;
    let sort_order = match numeric(input, "sort_order")? {
        Some(None) => return refuse(),
        sort_order => sort_order.flatten(),
    };
    let enabled = boolean(input, "enabled")?;
    let kind = group_type(input)?;

    let current_name: String = row.name.clone().unwrap_or_default();
    let current_type = row.kind.clone();
    let mut dirty: Vec<(&str, Assign)> = Vec::new();
    if let Some(name) = name {
        // `RestoresProviderNameWhenCleared`: a cleared name falls back to the provider's
        let name = name.unwrap_or_else(|| match &row.name_internal {
            Some(internal) if !php_trim(internal).is_empty() => internal.clone(),
            _ => current_name.clone(),
        });
        if name != current_name {
            dirty.push(("name", Assign::Text(name)));
        }
    }
    if let Some((_, text)) = &sort_order {
        // A decimal column read as text, compared to the number's text
        if row.sort_order.to_string() != *text {
            dirty.push(("sort_order", Assign::Numeric(text.clone())));
        }
    }
    if let Some(enabled) = enabled
        && Some(enabled) != row.enabled
    {
        dirty.push(("enabled", Assign::Bool(enabled)));
    }
    if let Some(kind) = kind
        && Some(&kind) != current_type.as_ref()
    {
        let opposite = Channel::query()
            .filter(col("channels.group_id").eq(id))
            .filter(col("channels.group_id").is_not_null())
            .filter(col("is_vod").eq(kind == "live"))
            .filter(col("channels.is_aio_failover_clone").eq(false))
            .exists()
            .await?;
        if opposite {
            return Ok(unprocessable(
                "Cannot change group type while it contains channels of the opposite type",
            ));
        }
        if row.is_merged {
            let children = Group::query()
                .filter(col("groups.parent_id").eq(id))
                .filter(col("groups.parent_id").is_not_null())
                .filter(col("groups.deleted_at").is_null())
                .exists()
                .await?;
            if children {
                return Ok(unprocessable(
                    "Cannot change a merged group's type while it has child groups",
                ));
            }
        }
        dirty.push(("type", Assign::Text(kind)));
    }

    if !dirty.is_empty() {
        // `assertMergedGroupRulesHold()` reads a folded group's parent
        if row.parent_id.is_some() {
            return refuse();
        }
        let mut values = Values::new();
        for (column, assign) in dirty {
            values = match assign {
                Assign::Text(text) => values.set(column, text),
                Assign::Numeric(text) => values.set(column, text.parse::<Decimal>().ok()),
                Assign::Bool(value) => values.set(column, value),
            };
        }
        Group::query()
            .filter(Group::id.eq(id))
            .update_values(values.set("updated_at", fresh_timestamp(call)))
            .await?;
    }

    let Some(row) = group_row(id).await? else {
        return refuse();
    };
    let mut group = group_resource(row).await?;
    if let Some((number, _)) = sort_order {
        group.insert("sort_order".into(), Value::Number(number));
    }
    Ok(php_json(
        200,
        &json!({ "success": true, "message": "Group updated successfully", "data": group }),
    ))
}

/// A group column's new value.
enum Assign {
    Text(String),
    Numeric(String),
    Bool(bool),
}

/// PHP's `trim()` (as `filled()` reads a value).
fn php_trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{0B}'])
}

/// The target group checks `moveChannels()` and `destroy()` share, as their 422 response.
async fn target_refusal(
    call: &Call<'_>,
    group: &GroupRow,
    target_id: i64,
    same_message: &str,
) -> Result<Result<GroupRow, Response>, Refused> {
    if target_id == group.id {
        return Ok(Err(unprocessable(same_message)));
    }
    let Some(target) = owned_group(call, target_id).await? else {
        return Ok(Err(unprocessable("Target group not found")));
    };
    if target.playlist_id != group.playlist_id {
        return Ok(Err(unprocessable("Target group must belong to the same playlist")));
    }
    if effective_type(&target) != effective_type(group) {
        return Ok(Err(unprocessable(
            "Target group must be the same type as the source group",
        )));
    }
    Ok(Ok(target))
}

/// `$group->channels()->update([...])` onto the target: the channels moved.
async fn move_channels(call: &Call<'_>, group_id: i64, target: &GroupRow) -> laravel::Result<u64> {
    Channel::query()
        .filter(col("channels.group_id").eq(group_id))
        .filter(col("channels.group_id").is_not_null())
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .update_values(
            Values::new()
                .set("group", target.name.clone())
                .set("group_id", target.id)
                .set("updated_at", fresh_timestamp(call)),
        )
        .await
}

/// `GroupController::moveChannels()`.
pub(super) async fn group_move_channels(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, group_move_channels_response(call, id).await)
}

async fn group_move_channels_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let Some(group) = owned_group(call, id).await? else {
        return Ok(group_not_found());
    };
    let Some(Some(target_id)) = integer(call.input.all(), "target_group_id", i64::MIN, i64::MAX)? else {
        return refuse();
    };
    all_exist("groups", &[target_id], call.user_id).await?;
    let target = match target_refusal(
        call,
        &group,
        target_id,
        "Target group must be different from the source group",
    )
    .await?
    {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    if target.is_merged {
        return Ok(unprocessable("Target group cannot be a merged group"));
    }
    let moved = move_channels(call, id, &target).await?;
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Channels moved successfully",
            "data": {
                "source_group_id": id,
                "target_group_id": target_id,
                "moved_channels": moved,
            },
        }),
    ))
}

/// `GroupController::destroy()`.
pub(super) async fn group_destroy(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, group_destroy_response(call, id).await)
}

async fn group_destroy_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    let Some(group) = owned_group(call, id).await? else {
        return Ok(group_not_found());
    };
    if !group.custom.unwrap_or(false) {
        return Ok(super::forbidden("Only custom groups can be deleted through the API"));
    }
    let input = call.input.all();
    let target_id = integer(input, "target_group_id", i64::MIN, i64::MAX)?.flatten();
    let force = boolean(input, "force")?.unwrap_or(false);
    if let Some(target_id) = target_id {
        all_exist("groups", &[target_id], call.user_id).await?;
    }

    let channel_count = group.channels_count;
    let target = match target_id {
        Some(target_id) => {
            match target_refusal(
                call,
                &group,
                target_id,
                "Target group must be different from the group being deleted",
            )
            .await?
            {
                Ok(target) => Some(target),
                Err(response) => return Ok(response),
            }
        }
        None if channel_count > 0 && !force => {
            return Ok(php_json(
                409,
                &json!({
                    "success": false,
                    "message": "Group contains channels. Provide target_group_id to move channels first, or force=true to delete channels with the group",
                    "data": { "channels_in_group": channel_count },
                }),
            ));
        }
        None => None,
    };
    // The `deleted` hook prunes the group from its playlist's auto-sync rules
    if prunes_auto_sync(&group).await? {
        return refuse();
    }

    let moved = db::transaction(async |_| {
        let moved = match &target {
            Some(target) => move_channels(call, id, target).await?,
            None => 0,
        };
        // `forceDelete()`: the channels foreign key cascades to any channels left
        Group::query().filter(Group::id.eq(id)).delete().await?;
        Ok(moved)
    })
    .await?;

    // Named `orphaned_channels` in the API, but these channels were deleted with the group
    let orphaned = (target.is_none() && channel_count > 0).then_some(channel_count);
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Group deleted successfully",
            "data": {
                "id": id,
                "name": group.name,
                "moved_channels": moved,
                "orphaned_channels": orphaned,
            },
        }),
    ))
}

/// Whether `Playlist::pruneAutoSyncGroupIds()` would change the group's playlist's rules
/// (or might: a config this doesn't read as a list of rules counts as a change).
async fn prunes_auto_sync(group: &GroupRow) -> laravel::Result<bool> {
    let Some(playlist_id) = group.playlist_id else {
        return Ok(false);
    };
    let id = group.id;
    let rule_type = match group.kind.as_deref() {
        Some("vod") => "vod_groups",
        _ => "live_groups",
    };
    let config = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>("auto_sync_to_custom_config")
        .await?
        .flatten();
    let rules = match config {
        None | Some(Value::Null) => return Ok(false),
        Some(Value::Array(rules)) => rules,
        Some(_) => return Ok(true),
    };
    Ok(rules.iter().any(|rule| {
        if rule.get("type").and_then(Value::as_str) != Some(rule_type) {
            return false;
        }
        match rule.get("groups") {
            None | Some(Value::Null) => false,
            Some(Value::Array(groups)) => groups.iter().any(|group| php::int(group) == id),
            Some(_) => true,
        }
    }))
}
