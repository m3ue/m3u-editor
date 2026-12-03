//! `App\Jobs\AutoSyncGroupsToCustomPlaylist`: add the channels (or series) of a source
//! playlist's selected groups to a custom playlist, tag them with their group, and on a full
//! sync remove what the rule added that is no longer in an active source group.
//!
//! The editor resolves the custom playlist's tags first (`AutoSyncGroupsToCustomPlaylist::
//! rustOptions()`), since Spatie's tags carry translated names, slugs and their own sort
//! order, then sends each group with the tag its items get. This runs the rest of `handle()`
//! up to the notification, which the editor sends with the source playlist's config prune.

use std::collections::{HashMap, HashSet};

use laravel::db::sqlx::{self, PgPool, Row};
use serde::{Deserialize, Serialize};

use crate::playlist_import::sql::{self, column};
use crate::preg::Pattern;

/// The custom playlist's morph alias (`Relation::morphMap()`).
const CUSTOM_PLAYLIST_MORPH: &str = "custom_playlist";

/// `PlaylistService::resolveCustomPlaylistRelationMeta()`'s tables for the item type.
struct Meta {
    pivot_table: &'static str,
    pivot_foreign_key: &'static str,
    pivot_related_key: &'static str,
    /// The items' morph class in `taggables`.
    item_model: &'static str,
    item_table: &'static str,
    group_column: &'static str,
}

impl Options {
    fn meta(&self) -> Meta {
        if self.is_series {
            Meta {
                pivot_table: "series_custom_playlist",
                pivot_foreign_key: "custom_playlist_id",
                pivot_related_key: "series_id",
                item_model: "App\\Models\\Series",
                item_table: "series",
                group_column: "category_id",
            }
        } else {
            Meta {
                pivot_table: "channel_custom_playlist",
                pivot_foreign_key: "custom_playlist_id",
                pivot_related_key: "channel_id",
                item_model: "App\\Models\\Channel",
                item_table: "channels",
                group_column: "group_id",
            }
        }
    }
}

/// One group the rule syncs, with the tag its items get (none when the rule's shared tag
/// was left empty).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupTag {
    pub id: i64,
    #[serde(default)]
    pub tag_id: Option<i64>,
}

/// `AutoSyncGroupsToCustomPlaylist`'s properties, with what `handle()` resolves before its
/// first query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub custom_playlist_id: i64,
    /// The source playlist, recorded as each added row's `auto_synced_playlist_id`.
    pub playlist_id: i64,
    pub is_series: bool,
    /// The custom playlist's group (or category) tag type.
    pub tag_type: String,
    /// The groups that still exist, in the rule's order.
    pub groups: Vec<GroupTag>,
    /// Every group id the rule selected.
    pub group_ids: Vec<i64>,
    /// The custom playlist's tags of `tag_type` before this rule attached its group tags.
    #[serde(default)]
    pub playlist_tag_ids: Vec<i64>,
    #[serde(default)]
    pub channel_ids: Vec<i64>,
    /// Compiled (`/…/u`) channel name patterns.
    #[serde(default)]
    pub channel_name_patterns: Vec<String>,
    pub sync_mode: String,
    /// The selected groups that are not soft-deleted (full sync only).
    #[serde(default)]
    pub active_group_ids: Vec<i64>,
    #[serde(default)]
    pub owns_all_tracked_rows: bool,
    #[serde(default)]
    pub sibling_group_ids: Vec<i64>,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub added: u64,
    pub removed: u64,
    pub detached_tags: u64,
}

/// The channel filter: picked ids, then name patterns (`@preg_match()`, so a pattern that
/// does not compile never matches).
struct ChannelFilter {
    picked: HashSet<i64>,
    patterns: Vec<Option<Pattern>>,
}

impl ChannelFilter {
    fn matches(&self, id: i64, names: [Option<&str>; 2]) -> bool {
        if self.picked.contains(&id) {
            return true;
        }
        names
            .into_iter()
            .flatten()
            .filter(|name| !name.is_empty())
            .any(|name| self.patterns.iter().flatten().any(|pattern| pattern.is_match(name)))
    }
}

/// `$item->title_custom ?? $item->title` and the same for the name.
fn names(row: &sqlx::postgres::PgRow) -> [Option<String>; 2] {
    [
        row.get::<Option<String>, _>("title_custom").or(row.get("title")),
        row.get::<Option<String>, _>("name_custom").or(row.get("name")),
    ]
}

pub async fn sync(options: &Options) -> Result<Counts, String> {
    let pool = sql::pool().await.map_err(|error| error.to_string())?;
    let filter = ChannelFilter {
        picked: options.channel_ids.iter().copied().collect(),
        patterns: options
            .channel_name_patterns
            .iter()
            .map(|pattern| Pattern::compile(pattern).ok())
            .collect(),
    };
    let has_channel_filter = !options.is_series && (!filter.picked.is_empty() || !filter.patterns.is_empty());

    let mut counts = Counts::default();
    for group in &options.groups {
        counts.added += add_group(&pool, options, group, has_channel_filter.then_some(&filter))
            .await
            .map_err(|error| error.to_string())?;
    }

    if options.sync_mode == "full_sync" {
        counts.removed = if has_channel_filter {
            remove_stale_filtered_channels(&pool, options, &filter).await
        } else {
            remove_stale(&pool, options).await
        }
        .map_err(|error| error.to_string())?;
        counts.detached_tags = detach_empty_tags(&pool, options)
            .await
            .map_err(|error| error.to_string())?;
    }

    Ok(counts)
}

/// The group's items, by id in chunks of 1000 (`chunkById()`), into the pivot and retagged.
async fn add_group(
    pool: &PgPool,
    options: &Options,
    group: &GroupTag,
    filter: Option<&ChannelFilter>,
) -> Result<u64, sqlx::Error> {
    let select = if options.is_series {
        "select \"id\" from \"series\" where \"series\".\"category_id\" = $1 and \"series\".\"category_id\" is not null \
         and \"id\" > $2 order by \"id\" asc limit 1000"
    } else {
        "select \"id\", \"title\", \"title_custom\", \"name\", \"name_custom\" from \"channels\" \
         where \"channels\".\"group_id\" = $1 and \"channels\".\"group_id\" is not null \
         and \"channels\".\"is_aio_failover_clone\" = false and \"id\" > $2 order by \"id\" asc limit 1000"
    };

    let mut added = 0;
    let mut last_id = 0_i64;
    loop {
        let rows = sqlx::query(select).bind(group.id).bind(last_id).fetch_all(pool).await?;
        let Some(last) = rows.last() else { break };
        last_id = last.get("id");
        let fetched = rows.len();

        let ids: Vec<i64> = rows
            .iter()
            .filter(|row| {
                filter.is_none_or(|filter| {
                    let [title, name] = names(row);
                    filter.matches(row.get("id"), [title.as_deref(), name.as_deref()])
                })
            })
            .map(|row| row.get("id"))
            .collect();

        if !ids.is_empty() {
            let pivot_rows: Vec<Vec<sql::Cell>> = ids
                .iter()
                .map(|id| {
                    vec![
                        sql::int(options.custom_playlist_id),
                        sql::int(*id),
                        sql::int(options.playlist_id),
                    ]
                })
                .collect();
            let meta = options.meta();
            let columns = [
                column(meta.pivot_foreign_key, "bigint"),
                column(meta.pivot_related_key, "bigint"),
                column("auto_synced_playlist_id", "bigint"),
            ];
            added += sql::insert_or_ignore(pool, meta.pivot_table, &columns, &pivot_rows).await?;

            if let Some(tag_id) = group.tag_id {
                retag_items(pool, options, tag_id, &ids).await?;
            }
        }

        if fetched < 1000 {
            break;
        }
    }
    Ok(added)
}

/// `PlaylistService::retagItems()`: drop the items' other tags of this playlist's type, then
/// tag them.
async fn retag_items(pool: &PgPool, options: &Options, tag_id: i64, ids: &[i64]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "delete from \"taggables\" where \"taggable_type\" = $1 and \"taggable_id\" = any($2) and \"tag_id\" = any($3)",
    )
    .bind(options.meta().item_model)
    .bind(ids)
    .bind(&options.playlist_tag_ids)
    .execute(pool)
    .await?;

    let rows: Vec<Vec<sql::Cell>> = ids
        .iter()
        .map(|id| vec![sql::int(tag_id), sql::int(*id), sql::text(options.meta().item_model)])
        .collect();
    sql::insert_or_ignore(
        pool,
        "taggables",
        &[
            column("tag_id", "bigint"),
            column("taggable_id", "bigint"),
            column("taggable_type", "varchar"),
        ],
        &rows,
    )
    .await?;
    Ok(())
}

/// Full sync without a channel filter: one delete of the rule's tracked rows whose item is
/// no longer in an active source group.
async fn remove_stale(pool: &PgPool, options: &Options) -> Result<u64, sqlx::Error> {
    let Meta {
        pivot_table: pivot,
        pivot_foreign_key: foreign_key,
        pivot_related_key: related_key,
        item_table,
        group_column,
        ..
    } = options.meta();

    // Only items in this rule's own selected groups (soft-deleted ones included) or with no
    // group left, unless the rule owns every row the source playlist added
    let own_groups = if options.owns_all_tracked_rows {
        String::new()
    } else {
        format!(
            " and \"{related_key}\" in (select \"id\" from \"{item_table}\" \
             where (\"{group_column}\" = any($3) or \"{group_column}\" is null))"
        )
    };
    let statement = format!(
        "delete from \"{pivot}\" where \"{foreign_key}\" = $1 and \"auto_synced_playlist_id\" = $2{own_groups} \
         and \"{related_key}\" not in (select \"id\" from \"{item_table}\" where \"{group_column}\" = any($4))"
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(options.custom_playlist_id)
        .bind(options.playlist_id)
        .bind(&options.group_ids)
        .bind(&options.active_group_ids)
        .execute(pool)
        .await?
        .rows_affected())
}

/// `removeStaleFilteredChannels()`: walk the rule's tracked rows by channel id, deleting
/// those no longer in an active source group or no longer passing the channel filter.
async fn remove_stale_filtered_channels(
    pool: &PgPool,
    options: &Options,
    filter: &ChannelFilter,
) -> Result<u64, sqlx::Error> {
    let active: HashSet<i64> = options.active_group_ids.iter().copied().collect();
    let selected: HashSet<i64> = options.group_ids.iter().copied().collect();
    let siblings: HashSet<i64> = options.sibling_group_ids.iter().copied().collect();
    let Meta {
        pivot_table: pivot,
        pivot_foreign_key: foreign_key,
        pivot_related_key: related_key,
        ..
    } = options.meta();

    let select = format!(
        "select \"{related_key}\" from \"{pivot}\" where \"{foreign_key}\" = $1 and \"auto_synced_playlist_id\" = $2 \
         and \"{related_key}\" > $3 order by \"{related_key}\" asc limit 1000"
    );
    let delete = format!(
        "delete from \"{pivot}\" where \"{foreign_key}\" = $1 and \"auto_synced_playlist_id\" = $2 \
         and \"{related_key}\" = any($3)"
    );

    let mut removed = 0;
    let mut last_id = 0_i64;
    loop {
        let channel_ids: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(select.clone()))
            .bind(options.custom_playlist_id)
            .bind(options.playlist_id)
            .bind(last_id)
            .fetch_all(pool)
            .await?;
        let Some(last) = channel_ids.last() else { break };
        last_id = *last;
        let fetched = channel_ids.len();

        let channels: HashMap<i64, sqlx::postgres::PgRow> = sqlx::query(
            "select \"id\", \"group_id\", \"title\", \"title_custom\", \"name\", \"name_custom\" from \"channels\" \
             where \"id\" = any($1)",
        )
        .bind(&channel_ids)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| (row.get("id"), row))
        .collect();

        let stale: Vec<i64> = channel_ids
            .iter()
            .copied()
            .filter(|channel_id| {
                let Some(channel) = channels.get(channel_id) else {
                    return true;
                };
                let group_id: Option<i64> = channel.get("group_id");

                // Outside this rule's own groups: a sibling rule added it
                if !options.owns_all_tracked_rows && group_id.is_some_and(|group_id| !selected.contains(&group_id)) {
                    return false;
                }
                let Some(group_id) = group_id.filter(|group_id| active.contains(group_id)) else {
                    return true;
                };
                // A sibling rule syncing the same group may have added it without this filter
                if siblings.contains(&group_id) {
                    return false;
                }
                let [title, name] = names(channel);
                !filter.matches(*channel_id, [title.as_deref(), name.as_deref()])
            })
            .collect();

        if !stale.is_empty() {
            removed += sqlx::query(sqlx::AssertSqlSafe(delete.clone()))
                .bind(options.custom_playlist_id)
                .bind(options.playlist_id)
                .bind(&stale)
                .execute(pool)
                .await?
                .rows_affected();
        }

        if fetched < 1000 {
            break;
        }
    }
    Ok(removed)
}

/// Detach the custom playlist's group tags that no longer tag any of its items, so removed
/// channels leave no empty groups behind.
async fn detach_empty_tags(pool: &PgPool, options: &Options) -> Result<u64, sqlx::Error> {
    let tag_ids: Vec<i64> = sqlx::query_scalar(
        "select \"tags\".\"id\" from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" \
         where \"taggables\".\"taggable_id\" = $1 and \"taggables\".\"taggable_type\" = $2 and \"tags\".\"type\" = $3 \
         order by \"tags\".\"order_column\" asc",
    )
    .bind(options.custom_playlist_id)
    .bind(CUSTOM_PLAYLIST_MORPH)
    .bind(&options.tag_type)
    .fetch_all(pool)
    .await?;

    let meta = options.meta();
    let still_has_items = format!(
        "select exists(select * from \"taggables\" where \"tag_id\" = $1 and \"taggable_type\" = $2 \
         and \"taggable_id\" in (select \"{}\" from \"{}\" where \"{}\" = $3))",
        meta.pivot_related_key, meta.pivot_table, meta.pivot_foreign_key
    );

    let mut detached = 0;
    for tag_id in tag_ids {
        let has_items: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(still_has_items.clone()))
            .bind(tag_id)
            .bind(meta.item_model)
            .bind(options.custom_playlist_id)
            .fetch_one(pool)
            .await?;
        if !has_items {
            detached += sqlx::query(
                "delete from \"taggables\" where \"taggables\".\"taggable_id\" = $1 \
                 and \"taggables\".\"taggable_type\" = $2 and \"taggables\".\"tag_id\" in ($3)",
            )
            .bind(options.custom_playlist_id)
            .bind(CUSTOM_PLAYLIST_MORPH)
            .bind(tag_id)
            .execute(pool)
            .await?
            .rows_affected();
        }
    }
    Ok(detached)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_filter_matches_picked_ids_then_names() {
        let filter = ChannelFilter {
            picked: [7].into_iter().collect(),
            patterns: vec![Pattern::compile("/^US\\b/u").ok(), Pattern::compile("/(/u").ok()],
        };
        assert!(filter.matches(7, [None, None]));
        assert!(filter.matches(1, [Some("Other"), Some("US News")]));
        assert!(!filter.matches(1, [Some(""), Some("UK News")]));
        // A pattern that does not compile never matches
        assert!(filter.patterns[1].is_none());
    }
}
