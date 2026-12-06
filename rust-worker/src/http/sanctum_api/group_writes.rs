//! The token API's group writes: `GroupController::store()`, `update()`, `moveChannels()`
//! and `destroy()`, for the JSON bodies `writes.rs` reads. A save the `Group` model's hooks
//! might refuse, and a delete that would prune a playlist's auto-sync rules, stay the
//! editor's.

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::super::response::php_json;
use super::writes::{
    Field, all_exist, answer, boolean, fresh_timestamp, integer, numeric, refuse, string, unprocessable,
};
use super::{Call, Refused, group_resource, group_row, not_found};
use crate::playlist::import::sql;
use crate::playlist::output::channels::Sql;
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
async fn owned_group(call: &Call<'_>, id: i64) -> laravel::Result<Option<PgRow>> {
    Ok(group_row(id)
        .await?
        .filter(|row| row.try_get::<Option<i64>, _>("user_id").ok().flatten() == Some(call.user_id)))
}

fn group_not_found() -> Response {
    not_found("Group not found")
}

/// The `type` a group compares by (`$group->type ?? 'live'`).
fn effective_type(row: &PgRow) -> laravel::Result<String> {
    Ok(row
        .try_get::<Option<String>, _>("type")?
        .unwrap_or_else(|| "live".into()))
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
    let mut insert = Sql::default();
    insert
        .push("insert into \"groups\" (\"name\", \"name_internal\", \"user_id\", \"playlist_id\", \"type\", \"sort_order\", \"enabled\", \"custom\", \"new\", \"updated_at\", \"created_at\") values (")
        .text(name)
        .push(", ");
    match name_internal {
        Some(name_internal) => insert.text(name_internal),
        None => insert.push("null"),
    };
    insert
        .push(", ")
        .int(call.user_id)
        .push(", ")
        .int(playlist_id)
        .push(", ")
        .text(kind)
        .push(", cast(")
        .text(
            sort_order
                .as_ref()
                .map_or_else(|| "9999".to_owned(), |(_, text)| text.clone()),
        )
        .push(" as numeric), ")
        .bool(enabled)
        .push(", ")
        .bool(true)
        .push(", ")
        .bool(true)
        .push(", cast(")
        .text(now.clone())
        .push(" as timestamp), cast(")
        .text(now)
        .push(" as timestamp)) returning \"id\"");
    let id: i64 = match insert.fetch_all().await?.first() {
        Some(row) => row.try_get("id")?,
        None => return refuse(),
    };

    let Some(row) = group_row(id).await? else {
        return refuse();
    };
    let mut group = group_resource(&row).await?;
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

    let current_name: String = row.try_get::<Option<String>, _>("name")?.unwrap_or_default();
    let current_type = row.try_get::<Option<String>, _>("type")?;
    let mut dirty: Vec<(&str, Assign)> = Vec::new();
    if let Some(name) = name {
        // `RestoresProviderNameWhenCleared`: a cleared name falls back to the provider's
        let name = name.unwrap_or_else(
            || match row.try_get::<Option<String>, _>("name_internal").ok().flatten() {
                Some(internal) if !php_trim(&internal).is_empty() => internal,
                _ => current_name.clone(),
            },
        );
        if name != current_name {
            dirty.push(("name", Assign::Text(name)));
        }
    }
    if let Some((_, text)) = &sort_order {
        // A decimal column read as text, compared to the number's text
        let current: Option<String> = row.try_get("sort_order")?;
        if current.as_deref() != Some(text.as_str()) {
            dirty.push(("sort_order", Assign::Numeric(text.clone())));
        }
    }
    if let Some(enabled) = enabled
        && Some(enabled) != row.try_get::<Option<bool>, _>("enabled")?
    {
        dirty.push(("enabled", Assign::Bool(enabled)));
    }
    if let Some(kind) = kind
        && Some(&kind) != current_type.as_ref()
    {
        let mut opposite = Sql::default();
        opposite
            .push("select 1 from \"channels\" where \"channels\".\"group_id\" = ")
            .int(id)
            .push(" and \"channels\".\"group_id\" is not null and \"is_vod\" = ")
            .bool(kind == "live")
            .push(" and \"channels\".\"is_aio_failover_clone\" = ")
            .bool(false)
            .push(" limit 1");
        if !opposite.fetch_all().await?.is_empty() {
            return Ok(unprocessable(
                "Cannot change group type while it contains channels of the opposite type",
            ));
        }
        if row.try_get::<bool, _>("is_merged")? {
            let mut children = Sql::default();
            children
                .push("select 1 from \"groups\" where \"groups\".\"parent_id\" = ")
                .int(id)
                .push(" and \"groups\".\"parent_id\" is not null and \"groups\".\"deleted_at\" is null limit 1");
            if !children.fetch_all().await?.is_empty() {
                return Ok(unprocessable(
                    "Cannot change a merged group's type while it has child groups",
                ));
            }
        }
        dirty.push(("type", Assign::Text(kind)));
    }

    if !dirty.is_empty() {
        // `assertMergedGroupRulesHold()` reads a folded group's parent
        if row.try_get::<Option<i64>, _>("parent_id")?.is_some() {
            return refuse();
        }
        let mut update = Sql::default();
        update.push("update \"groups\" set ");
        for (column, assign) in &dirty {
            update.push(&format!("\"{column}\" = "));
            match assign {
                Assign::Text(text) => update.text(text.clone()),
                Assign::Numeric(text) => update.push("cast(").text(text.clone()).push(" as numeric)"),
                Assign::Bool(value) => update.bool(*value),
            };
            update.push(", ");
        }
        update
            .push("\"updated_at\" = cast(")
            .text(fresh_timestamp(call))
            .push(" as timestamp) where \"id\" = ")
            .int(id);
        update.fetch_all().await?;
    }

    let Some(row) = group_row(id).await? else {
        return refuse();
    };
    let mut group = group_resource(&row).await?;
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
    group: &PgRow,
    target_id: i64,
    same_message: &str,
) -> Result<Result<PgRow, Response>, Refused> {
    if target_id == group.try_get::<i64, _>("id")? {
        return Ok(Err(unprocessable(same_message)));
    }
    let Some(target) = owned_group(call, target_id).await? else {
        return Ok(Err(unprocessable("Target group not found")));
    };
    if target.try_get::<Option<i64>, _>("playlist_id")? != group.try_get::<Option<i64>, _>("playlist_id")? {
        return Ok(Err(unprocessable("Target group must belong to the same playlist")));
    }
    if effective_type(&target)? != effective_type(group)? {
        return Ok(Err(unprocessable(
            "Target group must be the same type as the source group",
        )));
    }
    Ok(Ok(target))
}

/// `$group->channels()->update([...])` onto the target, as one statement's text.
fn move_statement(call: &Call<'_>, group_id: i64, target: &PgRow) -> laravel::Result<Sql> {
    let mut sql = Sql::default();
    sql.push("with \"moved\" as (update \"channels\" set \"group\" = ");
    match target.try_get::<Option<String>, _>("name")? {
        Some(name) => sql.text(name),
        None => sql.push("null"),
    };
    sql.push(", \"group_id\" = ")
        .int(target.try_get::<i64, _>("id")?)
        .push(", \"updated_at\" = cast(")
        .text(fresh_timestamp(call))
        .push(" as timestamp) where \"channels\".\"group_id\" = ")
        .int(group_id)
        .push(" and \"channels\".\"group_id\" is not null and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(" returning 1) select count(*) as \"aggregate\" from \"moved\"");
    Ok(sql)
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
    if target.try_get::<bool, _>("is_merged")? {
        return Ok(unprocessable("Target group cannot be a merged group"));
    }
    let moved = super::count(move_statement(call, id, &target)?).await?;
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
    if !group.try_get::<Option<bool>, _>("custom")?.unwrap_or(false) {
        return Ok(super::forbidden("Only custom groups can be deleted through the API"));
    }
    let input = call.input.all();
    let target_id = integer(input, "target_group_id", i64::MIN, i64::MAX)?.flatten();
    let force = boolean(input, "force")?.unwrap_or(false);
    if let Some(target_id) = target_id {
        all_exist("groups", &[target_id], call.user_id).await?;
    }

    let channel_count = group.try_get::<i64, _>("channels_count")?;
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

    let pool = sql::pool().await?;
    let mut tx = pool.begin().await?;
    let mut moved = 0;
    if let Some(target) = &target {
        let row = move_statement(call, id, target)?
            .into_query()
            .fetch_one(&mut *tx)
            .await?;
        moved = row.try_get::<i64, _>("aggregate")?;
    }
    // `forceDelete()`: the channels foreign key cascades to any channels left
    let mut delete = Sql::default();
    delete.push("delete from \"groups\" where \"id\" = ").int(id);
    delete.into_query().execute(&mut *tx).await?;
    tx.commit().await?;

    // Named `orphaned_channels` in the API, but these channels were deleted with the group
    let orphaned = (target.is_none() && channel_count > 0).then_some(channel_count);
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Group deleted successfully",
            "data": {
                "id": id,
                "name": group.try_get::<Option<String>, _>("name")?,
                "moved_channels": moved,
                "orphaned_channels": orphaned,
            },
        }),
    ))
}

/// Whether `Playlist::pruneAutoSyncGroupIds()` would change the group's playlist's rules
/// (or might: a config this doesn't read as a list of rules counts as a change).
async fn prunes_auto_sync(group: &PgRow) -> laravel::Result<bool> {
    let Some(playlist_id) = group.try_get::<Option<i64>, _>("playlist_id")? else {
        return Ok(false);
    };
    let id = group.try_get::<i64, _>("id")?;
    let rule_type = match group.try_get::<Option<String>, _>("type")?.as_deref() {
        Some("vod") => "vod_groups",
        _ => "live_groups",
    };
    let mut sql = Sql::default();
    sql.push("select \"auto_sync_to_custom_config\"::text as \"config\" from \"playlists\" where \"id\" = ")
        .int(playlist_id)
        .push(" limit 1");
    let config = match sql.fetch_all().await?.first() {
        Some(row) => row.try_get::<Option<String>, _>("config")?,
        None => None,
    };
    let rules = match config.map(|config| serde_json::from_str::<Value>(&config)) {
        None | Some(Ok(Value::Null)) => return Ok(false),
        Some(Ok(Value::Array(rules))) => rules,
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
