//! `RunCustomPlaylistProcessing`: a custom playlist's enabled processing rules (natural sort or
//! renumber the channels of its groups), each one `SortService` statement, as PHP runs it
//! (raw SQL there too: a window function update over the playlist's pivot rows).

use std::time::Instant;

use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, col};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::playlist::import::sql;
use crate::support::{json, numbers};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub custom_playlist_id: i64,
    /// The playlist's uuid: its group tags' type.
    pub uuid: String,
    /// `enabledProcessingRules()`.
    pub rules: Vec<Value>,
}

/// The rules run, for the notification.
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub sort_rules: u32,
    pub renumber_rules: u32,
    pub completed_in: f64,
}

pub async fn run(options: &Options) -> Result<Counts, String> {
    let started = Instant::now();
    let mut counts = Counts::default();
    for rule in &options.rules {
        let text = |name: &str, default: &str| {
            rule.get(name)
                .filter(|value| !value.is_null())
                .map_or(default.to_string(), json::to_string)
        };
        let action = text("action", "sort_alpha");
        let ids = channel_ids(options, rule).await?;
        if ids.is_empty() {
            continue;
        }
        if action == "sort_alpha" {
            sort_alpha(
                options.custom_playlist_id,
                &ids,
                &text("sort", "ASC"),
                &text("column", "title"),
            )
            .await?;
            counts.sort_rules += 1;
        } else if action == "recount" {
            let start = rule
                .get("start")
                .map_or(1, |value| numbers::int(&json::to_string(value)));
            recount(options.custom_playlist_id, &ids, start).await?;
            counts.renumber_rules += 1;
        }
    }
    counts.completed_in = numbers::round(started.elapsed().as_secs_f64(), 2);
    Ok(counts)
}

/// The rule's channels: the playlist's (live, VOD or all; failover clones left out, as the
/// model's scope does), in the selected groups (by tag name) unless "all".
async fn channel_ids(options: &Options, rule: &Value) -> Result<Vec<i64>, String> {
    let kind = rule.get("type").and_then(Value::as_str).unwrap_or("all");
    let groups: Vec<String> = match rule.get("groups") {
        None | Some(Value::Null) => vec!["all".into()],
        Some(Value::Array(items)) => items.iter().map(json::to_string).collect(),
        Some(value) => vec![json::to_string(value)],
    };
    let all_groups = groups.is_empty() || groups.iter().any(|group| group == "all");

    let tagged = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("channels.id").eq(col("taggables.taggable_id")))
        .filter(col("taggables.taggable_type").eq("App\\Models\\Channel"))
        .filter(col("tags.type").eq(options.uuid.clone()))
        .filter(col("tags.name->en").is_in(groups));
    db::table("channels")
        .join(
            "channel_custom_playlist",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        )
        .filter(col("channel_custom_playlist.custom_playlist_id").eq(options.custom_playlist_id))
        .filter(col("channels.is_aio_failover_clone").eq(false))
        .when(kind == "live", |query| query.filter(col("channels.is_vod").eq(false)))
        .when(kind == "vod", |query| query.filter(col("channels.is_vod").eq(true)))
        .when(!all_groups, |query| query.filter(db::exists(tagged)))
        .pluck::<i64>("channels.id")
        .await
        .map_err(|error| error.to_string())
}

/// The unique ids as `SortService` inlines them.
fn id_list(ids: &[i64]) -> String {
    let mut seen = std::collections::HashSet::new();
    ids.iter()
        .filter(|id| seen.insert(**id))
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// `SortService::bulkSortAlphaCustomPlaylistChannels()` (PostgreSQL).
async fn sort_alpha(playlist_id: i64, ids: &[i64], order: &str, column: &str) -> Result<(), String> {
    let direction = if order.to_uppercase() == "DESC" { "DESC" } else { "ASC" };
    let order_by = match column {
        "title" => "COALESCE(c.title_custom, c.title)",
        "name" => "COALESCE(c.name_custom, c.name)",
        "stream_id" => "COALESCE(c.stream_id_custom, c.stream_id)",
        "channel" => "COALESCE(ccp2.channel_number, c.channel)",
        _ => return Err("Invalid sort column provided.".into()),
    };
    let tiebreak = format!(
        "{}, ccp2.channel_id {direction}",
        if column == "channel" {
            format!(
                ", COALESCE(CASE WHEN ccp2.channel_number IS NOT NULL THEN ccp2.channel_minor ELSE c.channel_minor END, 0) {direction}"
            )
        } else {
            String::new()
        }
    );
    let ids = id_list(ids);
    sql::connection()
        .map_err(|error| error.to_string())?
        .query(AssertSqlSafe(format!(
            "UPDATE channel_custom_playlist ccp SET sort = t.rn FROM (SELECT ccp2.channel_id, \
         ROW_NUMBER() OVER (ORDER BY m3u_natural_sort_key(({order_by})::text) {direction}{tiebreak}) AS rn \
         FROM channel_custom_playlist ccp2 JOIN channels c ON c.id = ccp2.channel_id \
         WHERE ccp2.custom_playlist_id = $1 AND ccp2.channel_id IN ({ids})) t \
         WHERE ccp.custom_playlist_id = $2 AND ccp.channel_id = t.channel_id AND ccp.channel_id IN ({ids})"
        )))
        .bind(playlist_id)
        .bind(playlist_id)
        .update()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// `SortService::bulkRecountCustomPlaylistChannels()` (PostgreSQL).
async fn recount(playlist_id: i64, ids: &[i64], start: i64) -> Result<(), String> {
    let offset = (start - 1).max(0);
    let ids = id_list(ids);
    sql::connection()
        .map_err(|error| error.to_string())?
        .query(AssertSqlSafe(format!(
        "UPDATE channel_custom_playlist ccp SET channel_number = t.rn + $1, channel_minor = NULL FROM (SELECT ccp2.channel_id, \
         ROW_NUMBER() OVER (ORDER BY COALESCE(ccp2.sort, c.sort), c.channel, c.id) AS rn \
         FROM channel_custom_playlist ccp2 JOIN channels c ON c.id = ccp2.channel_id \
         WHERE ccp2.custom_playlist_id = $2 AND ccp2.channel_id IN ({ids})) t \
         WHERE ccp.custom_playlist_id = $3 AND ccp.channel_id = t.channel_id AND ccp.channel_id IN ({ids})"
    )))
    .bind(offset)
    .bind(playlist_id)
    .bind(playlist_id)
    .update()
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}
