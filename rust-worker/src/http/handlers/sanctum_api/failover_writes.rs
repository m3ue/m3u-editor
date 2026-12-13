//! The token API's failover writes: `ChannelController::setFailovers()`, `clearFailovers()`,
//! `bulkSetFailovers()` and `triggerFailover()`, each after its rules (`rules`).

use laravel::db::{self, Values, col};
use laravel::prelude::*;
use serde_json::{Value, json};

use super::writes::{answer, boolean, fresh_timestamp, refuse, unprocessable};
use super::{Call, Refused, failover_resources, not_found, rules, validated};
use crate::http::response::php_json;
use crate::models::{Channel, ChannelFailover};

/// `Channel::where('user_id', $user)->find($id)` (clones excluded): whether it's found.
async fn owned_channel_exists(call: &Call<'_>, id: i64) -> laravel::Result<bool> {
    Channel::query()
        .filter(col("user_id").eq(call.user_id))
        .filter(Channel::id.eq(id))
        .filter(Channel::is_aio_failover_clone.eq(false))
        .exists()
        .await
}

/// Validated channel ids.
fn ids(value: Option<&Value>) -> Result<Vec<i64>, Refused> {
    let Some(Value::Array(items)) = value else {
        return refuse();
    };
    items.iter().map(|item| item.as_i64().ok_or(Refused::Editor)).collect()
}

/// Validated `sometimes|nullable|array` metadata as `$metadata ? json_encode($metadata) : null`
/// stores it: through PHP's arrays, where an object keyed `0..n` is a list and an empty one
/// `[]`.
fn metadata(value: Option<&Value>) -> Result<Option<String>, Refused> {
    fn through_php(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(through_php).collect()),
            Value::Object(map) => {
                let listed = map.keys().enumerate().all(|(index, key)| *key == index.to_string());
                if listed {
                    Value::Array(map.values().map(through_php).collect())
                } else {
                    Value::Object(map.iter().map(|(key, item)| (key.clone(), through_php(item))).collect())
                }
            }
            scalar => scalar.clone(),
        }
    }
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) if items.is_empty() => Ok(None),
        Some(Value::Object(map)) if map.is_empty() => Ok(None),
        Some(value @ (Value::Array(_) | Value::Object(_))) => Ok(Some(through_php(value).to_string())),
        Some(_) => refuse(),
    }
}

/// One mapping's failover rows, `sort` by position.
struct Mapping {
    primary: i64,
    failovers: Vec<i64>,
    metadata: Option<String>,
}

/// Inserts each mapping's failover rows, then (when asked) disables the enabled failover
/// channels, in one transaction: the deactivated count.
async fn replace_failovers(call: &Call<'_>, mappings: &[Mapping], deactivate: bool) -> laravel::Result<u64> {
    let now = fresh_timestamp(call);
    let primaries: Vec<i64> = mappings.iter().map(|mapping| mapping.primary).collect();
    let rows: Vec<(&Mapping, usize, i64)> = mappings
        .iter()
        .flat_map(|mapping| {
            mapping
                .failovers
                .iter()
                .enumerate()
                .map(move |(sort, id)| (mapping, sort, *id))
        })
        .collect();

    db::transaction(async |_| {
        ChannelFailover::query()
            .filter(col("channel_id").is_in(primaries.clone()))
            .filter(col("user_id").eq(call.user_id))
            .delete()
            .await?;

        // `array_chunk($records, 500)`
        for chunk in rows.chunks(500) {
            let records: Vec<Values> = chunk
                .iter()
                .map(|(mapping, sort, id)| {
                    // The stored JSON text, which `jsonb` normalizes either way
                    let metadata = mapping
                        .metadata
                        .as_deref()
                        .and_then(|text| serde_json::from_str::<Value>(text).ok());
                    Values::new()
                        .set("user_id", call.user_id)
                        .set("channel_id", mapping.primary)
                        .set("channel_failover_id", *id)
                        .set("sort", *sort as i64)
                        .set("metadata", metadata)
                        .set("created_at", now)
                        .set("updated_at", now)
                })
                .collect();
            db::table("channel_failovers").insert(records).await?;
        }

        if !deactivate {
            return Ok(0);
        }
        // A mass update: `updated_at` and no observers, clones excluded by the global scope
        let mut failovers: Vec<i64> = rows.iter().map(|(_, _, id)| *id).collect();
        failovers.sort_unstable();
        failovers.dedup();
        Channel::query()
            .filter(col("user_id").eq(call.user_id))
            .filter(col("id").is_in(failovers))
            .filter(col("enabled").eq(true))
            .filter(Channel::is_aio_failover_clone.eq(false))
            .update_values(Values::new().set("enabled", false).set("updated_at", now))
            .await
    })
    .await
}

/// `ChannelController::setFailovers()`.
pub(super) async fn set_failovers(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    answer(call, set_failovers_response(call, id).await)
}

async fn set_failovers_response(call: &Call<'_>, id: i64) -> Result<Response, Refused> {
    if !owned_channel_exists(call, id).await? {
        return Ok(not_found("Channel not found"));
    }
    let input = &validated!(
        call,
        &[
            ("failover_channel_ids", "required|array|min:1"),
            ("failover_channel_ids.*", "integer|distinct|exists:channels"),
            ("deactivate_failover_channels", "sometimes|boolean"),
            ("metadata", "sometimes|nullable|array"),
        ]
    );
    let failovers = ids(input.get("failover_channel_ids"))?;
    let deactivate = boolean(input, "deactivate_failover_channels")?.unwrap_or(false);
    let metadata = metadata(input.get("metadata"))?;
    if failovers.contains(&id) {
        return Ok(unprocessable("A channel cannot be its own failover"));
    }

    let mapping = Mapping {
        primary: id,
        failovers,
        metadata,
    };
    let deactivated = replace_failovers(call, std::slice::from_ref(&mapping), deactivate).await?;
    let failovers = failover_resources(id).await?;
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": format!("{} failover(s) set for channel {id}", failovers.len()),
            "data": {
                "channel_id": id,
                "failovers": failovers,
                "deactivated_count": deactivated,
            },
        }),
    ))
}

/// `ChannelController::clearFailovers()`.
pub(super) async fn clear_failovers(call: &Call<'_>, id: i64) -> laravel::Result<Response> {
    if !owned_channel_exists(call, id).await? {
        return Ok(not_found("Channel not found"));
    }
    let removed = ChannelFailover::query()
        .filter(col("channel_id").eq(id))
        .filter(col("user_id").eq(call.user_id))
        .delete()
        .await?;
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": format!("Failovers cleared for channel {id}"),
            "data": {
                "channel_id": id,
                "removed_count": removed,
            },
        }),
    ))
}

/// `ChannelController::bulkSetFailovers()`.
pub(super) async fn bulk_set_failovers(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, bulk_set_failovers_response(call).await)
}

async fn bulk_set_failovers_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = &validated!(
        call,
        &[
            ("mappings", "required|array|min:1"),
            (
                "mappings.*.primary_channel_id",
                "required|integer|distinct|exists:channels"
            ),
            // Duplicates only within a mapping: `distinct` on the items would compare every
            // mapping's failovers together
            ("mappings.*.failover_channel_ids", "required|array|min:1|distinct_items"),
            ("mappings.*.failover_channel_ids.*", "integer|exists:channels"),
            ("mappings.*.metadata", "sometimes|nullable|array"),
            ("deactivate_failover_channels", "sometimes|boolean"),
        ]
    );
    let items: Vec<&Value> = match input.get("mappings") {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(items)) => items.values().collect(),
        _ => return refuse(),
    };
    let mut mappings = Vec::new();
    for item in items {
        let Value::Object(item) = item else {
            return refuse();
        };
        let Some(primary) = item.get("primary_channel_id").and_then(Value::as_i64) else {
            return refuse();
        };
        mappings.push(Mapping {
            primary,
            failovers: ids(item.get("failover_channel_ids"))?,
            metadata: metadata(item.get("metadata"))?,
        });
    }
    let deactivate = boolean(input, "deactivate_failover_channels")?.unwrap_or(false);

    for (index, mapping) in mappings.iter().enumerate() {
        if mapping.failovers.contains(&mapping.primary) {
            return Ok(unprocessable(&format!(
                "Mapping at index {index}: a channel cannot be its own failover"
            )));
        }
    }

    let deactivated = replace_failovers(call, &mappings, deactivate).await?;
    let created: usize = mappings.iter().map(|mapping| mapping.failovers.len()).sum();
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": format!("Failovers set for {} channel(s)", mappings.len()),
            "data": {
                "mappings_applied": mappings.len(),
                "total_failovers_created": created,
                "deactivated_count": deactivated,
            },
        }),
    ))
}

/// `ChannelController::triggerFailover()`.
pub(super) async fn trigger_failover(call: &Call<'_>) -> laravel::Result<Response> {
    answer(call, trigger_failover_response(call).await)
}

async fn trigger_failover_response(call: &Call<'_>) -> Result<Response, Refused> {
    let input = &validated!(
        call,
        &[("channel_id", "required|integer"), ("active_only", "sometimes|boolean")]
    );
    let Some(channel_id) = input.get("channel_id").and_then(Value::as_i64) else {
        return refuse();
    };
    let active_only = boolean(input, "active_only")?.unwrap_or(true);
    if !owned_channel_exists(call, channel_id).await? {
        return Ok(not_found("Channel not found"));
    }
    Ok(
        match crate::proxy::client::trigger_failover_for_channel(channel_id, active_only).await {
            Ok(stream_ids) => php_json(
                200,
                &json!({
                    "success": true,
                    "triggered_count": stream_ids.len(),
                    "stream_ids": stream_ids,
                }),
            ),
            Err(error) => php_json(502, &json!({ "success": false, "message": error })),
        },
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Refused, metadata};

    #[test]
    fn stores_metadata_as_php_encodes_it() {
        assert_eq!(metadata(None).ok(), Some(None));
        assert_eq!(metadata(Some(&json!(null))).ok(), Some(None));
        assert_eq!(metadata(Some(&json!([]))).ok(), Some(None));
        assert_eq!(metadata(Some(&json!({}))).ok(), Some(None));
        assert_eq!(
            metadata(Some(&json!({"source": " api", "rank": [1, 2.5, null, true]}))).ok(),
            Some(Some(r#"{"source":" api","rank":[1,2.5,null,true]}"#.into()))
        );
        assert_eq!(
            metadata(Some(&json!(["a", "b"]))).ok(),
            Some(Some(r#"["a","b"]"#.into()))
        );
        // PHP decodes these objects to arrays it encodes as a list, or an empty one as `[]`
        assert_eq!(
            metadata(Some(&json!({"0": "a", "1": {}}))).ok(),
            Some(Some(r#"["a",[]]"#.into()))
        );
        assert!(matches!(metadata(Some(&json!("text"))), Err(Refused::Editor)));
    }
}
