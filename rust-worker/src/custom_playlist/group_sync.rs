//! `App\Jobs\AutoSyncGroupsToCustomPlaylist`: add the channels (or series) of a source
//! playlist's selected groups to a custom playlist, tag them with their group, and on a full
//! sync remove what the rule added that is no longer in an active source group.
//!
//! The custom playlist's tags are resolved first (`AutoSyncGroupsToCustomPlaylist::
//! rustOptions()`, or `auto_sync::options()` for the sync pipeline), and each group sent with
//! the tag its items get. This runs the rest of `handle()` up to the notification, which goes
//! out with the source playlist's config prune (the editor's `PlaylistRulesRun`, or
//! `auto_sync::completed()`).

use std::collections::{HashMap, HashSet};

use laravel::db::{self, col, values};
use laravel::stream::TryStreamExt;
use serde::{Deserialize, Serialize};

use crate::models::{Channel, Series};
use crate::support::pcre::Pattern;

/// The custom playlist's morph alias (`Relation::morphMap()`).
pub(crate) const CUSTOM_PLAYLIST_MORPH: &str = "custom_playlist";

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
fn names(
    title: &Option<String>,
    title_custom: &Option<String>,
    name: &Option<String>,
    name_custom: &Option<String>,
) -> [Option<String>; 2] {
    [
        title_custom.clone().or(title.clone()),
        name_custom.clone().or(name.clone()),
    ]
}

pub async fn sync(options: &Options) -> Result<Counts, String> {
    let filter = ChannelFilter {
        picked: options.channel_ids.iter().copied().collect(),
        patterns: options
            .channel_name_patterns
            .iter()
            .map(|pattern| Pattern::compile(pattern).ok())
            .collect(),
    };
    let has_channel_filter = !options.is_series && (!filter.picked.is_empty() || !filter.patterns.is_empty());

    let run = async {
        let mut counts = Counts::default();
        for group in &options.groups {
            counts.added += add_group(options, group, has_channel_filter.then_some(&filter)).await?;
        }
        if options.sync_mode == "full_sync" {
            counts.removed = if has_channel_filter {
                remove_stale_filtered_channels(options, &filter).await?
            } else {
                remove_stale(options).await?
            };
            counts.detached_tags = detach_empty_tags(options).await?;
        }
        Ok::<_, laravel::Error>(counts)
    };
    run.await.map_err(|error| error.to_string())
}

/// `$group->channels()` / `$category->series()` by id in chunks of 1000 (`chunkById()`), into
/// the pivot with `DB::table($pivot)->insertOrIgnore()` and retagged.
async fn add_group(options: &Options, group: &GroupTag, filter: Option<&ChannelFilter>) -> laravel::Result<u64> {
    let mut added = 0;
    if options.is_series {
        let mut pages = Series::query()
            .filter(Series::category_id.eq(group.id))
            .chunk_by_id(1000);
        while let Some(page) = pages.try_next().await? {
            let ids: Vec<i64> = page.iter().map(|series| series.id).collect();
            added += add_items(options, group, &ids).await?;
        }
    } else {
        let mut pages = Channel::query()
            .filter(Channel::group_id.eq(group.id) & Channel::is_aio_failover_clone.eq(false))
            .chunk_by_id(1000);
        while let Some(page) = pages.try_next().await? {
            let ids: Vec<i64> = page
                .iter()
                .filter(|channel| {
                    filter.is_none_or(|filter| {
                        let [title, name] = names(
                            &channel.title,
                            &channel.title_custom,
                            &channel.name,
                            &channel.name_custom,
                        );
                        filter.matches(channel.id, [title.as_deref(), name.as_deref()])
                    })
                })
                .map(|channel| channel.id)
                .collect();
            added += add_items(options, group, &ids).await?;
        }
    }
    Ok(added)
}

/// One chunk's pivot rows and tags.
async fn add_items(options: &Options, group: &GroupTag, ids: &[i64]) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let meta = options.meta();
    let rows: Vec<_> = ids
        .iter()
        .map(|id| {
            if options.is_series {
                values! { custom_playlist_id: options.custom_playlist_id, series_id: *id, auto_synced_playlist_id: options.playlist_id }
            } else {
                values! { custom_playlist_id: options.custom_playlist_id, channel_id: *id, auto_synced_playlist_id: options.playlist_id }
            }
        })
        .collect();
    let added = db::table(meta.pivot_table).insert_or_ignore(rows).await?;
    if let Some(tag_id) = group.tag_id {
        retag_items(options, tag_id, ids).await?;
    }
    Ok(added)
}

/// `PlaylistService::retagItems()`: drop the items' other tags of this playlist's type, then
/// tag them.
async fn retag_items(options: &Options, tag_id: i64, ids: &[i64]) -> laravel::Result<()> {
    let item_model = options.meta().item_model;
    db::table("taggables")
        .filter(col("taggable_type").eq(item_model))
        .filter(col("taggable_id").is_in(ids.iter().copied()))
        .filter(col("tag_id").is_in(options.playlist_tag_ids.iter().copied()))
        .delete()
        .await?;
    let rows: Vec<_> = ids
        .iter()
        .map(|id| values! { tag_id: tag_id, taggable_id: *id, taggable_type: item_model })
        .collect();
    db::table("taggables").insert_or_ignore(rows).await?;
    Ok(())
}

/// The rule's tracked pivot rows: `DB::table($pivot)->where($foreignKey)->where('auto_synced_playlist_id')`.
fn tracked_rows(options: &Options) -> db::Builder {
    let meta = options.meta();
    db::table(meta.pivot_table)
        .filter(col(meta.pivot_foreign_key).eq(options.custom_playlist_id))
        .filter(col("auto_synced_playlist_id").eq(options.playlist_id))
}

/// Full sync without a channel filter: one delete of the rule's tracked rows whose item is
/// no longer in an active source group.
async fn remove_stale(options: &Options) -> laravel::Result<u64> {
    let meta = options.meta();
    let mut query = tracked_rows(options);
    // Only items in this rule's own selected groups (soft-deleted ones included) or with no
    // group left, unless the rule owns every row the source playlist added
    if !options.owns_all_tracked_rows {
        let own_items = db::table(meta.item_table)
            .select(["id"])
            .filter(col(meta.group_column).is_in(options.group_ids.iter().copied()) | col(meta.group_column).is_null());
        query = query.filter(col(meta.pivot_related_key).is_in(own_items));
    }
    let present = db::table(meta.item_table)
        .select(["id"])
        .filter(col(meta.group_column).is_in(options.active_group_ids.iter().copied()));
    query
        .filter(col(meta.pivot_related_key).is_not_in(present))
        .delete()
        .await
}

#[derive(db::FromRow)]
struct TrackedChannel {
    channel_id: i64,
}

#[derive(db::FromRow)]
struct ChannelNames {
    id: i64,
    group_id: Option<i64>,
    title: Option<String>,
    title_custom: Option<String>,
    name: Option<String>,
    name_custom: Option<String>,
}

/// `removeStaleFilteredChannels()`: walk the rule's tracked rows by channel id
/// (`chunkById(1000, …, $pivotRelatedKey)`), deleting those no longer in an active source
/// group or no longer passing the channel filter.
async fn remove_stale_filtered_channels(options: &Options, filter: &ChannelFilter) -> laravel::Result<u64> {
    let active: HashSet<i64> = options.active_group_ids.iter().copied().collect();
    let selected: HashSet<i64> = options.group_ids.iter().copied().collect();
    let siblings: HashSet<i64> = options.sibling_group_ids.iter().copied().collect();

    let mut removed = 0;
    let mut pages = tracked_rows(options)
        .select(["channel_id"])
        .chunk_by_id::<TrackedChannel>(1000, "channel_id");
    while let Some(page) = pages.try_next().await? {
        let channel_ids: Vec<i64> = page.iter().map(|row| row.channel_id).collect();
        // `DB::table('channels')->whereIn('id', …)->get([...])`
        let channels: HashMap<i64, ChannelNames> = db::table("channels")
            .select(["id", "group_id", "title", "title_custom", "name", "name_custom"])
            .filter(col("id").is_in(channel_ids.iter().copied()))
            .get::<ChannelNames>()
            .await?
            .into_iter()
            .map(|channel| (channel.id, channel))
            .collect();

        let stale: Vec<i64> = channel_ids
            .iter()
            .copied()
            .filter(|channel_id| {
                let Some(channel) = channels.get(channel_id) else {
                    return true;
                };
                let group_id = channel.group_id;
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
                let [title, name] = names(
                    &channel.title,
                    &channel.title_custom,
                    &channel.name,
                    &channel.name_custom,
                );
                !filter.matches(*channel_id, [title.as_deref(), name.as_deref()])
            })
            .collect();

        if !stale.is_empty() {
            removed += tracked_rows(options)
                .filter(col("channel_id").is_in(stale.iter().copied()))
                .delete()
                .await?;
        }
    }
    Ok(removed)
}

/// Detach the custom playlist's group tags that no longer tag any of its items, so removed
/// channels leave no empty groups behind (`tagsWithType()`, then `detachTag()`).
async fn detach_empty_tags(options: &Options) -> laravel::Result<u64> {
    let tag_ids: Vec<i64> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_id").eq(options.custom_playlist_id))
        .filter(col("taggables.taggable_type").eq(CUSTOM_PLAYLIST_MORPH))
        .filter(col("tags.type").eq(options.tag_type.as_str()))
        .order_by(col("tags.order_column"))
        .pluck::<i64>("tags.id")
        .await?;

    let meta = options.meta();
    let mut detached = 0;
    for tag_id in tag_ids {
        let items = db::table(meta.pivot_table)
            .select([meta.pivot_related_key])
            .filter(col(meta.pivot_foreign_key).eq(options.custom_playlist_id));
        let still_has_items = db::table("taggables")
            .filter(col("tag_id").eq(tag_id) & col("taggable_type").eq(meta.item_model))
            .filter(col("taggable_id").is_in(items))
            .exists()
            .await?;
        if !still_has_items {
            detached += db::table("taggables")
                .filter(col("taggable_id").eq(options.custom_playlist_id))
                .filter(col("taggable_type").eq(CUSTOM_PLAYLIST_MORPH))
                .filter(col("tag_id").eq(tag_id))
                .delete()
                .await?;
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
