//! `get_live_categories`, `get_vod_categories` and `get_series_categories`
//! (`XtreamCategoryService`).
//!
//! These lists come out in the order PostgreSQL returns the editor's unordered Eloquent
//! queries, then stably sorted, so ties keep that order. The builder writes the same
//! statements Eloquent does, so they plan (and return rows) the same way.

use std::cmp::Ordering;
use std::collections::HashMap;

use laravel::db::{self, Builder, Condition, Selection, col};
use laravel::numeric::Decimal;
use serde_json::{Value, json};

use super::{Context, Reply};
use crate::playlist::output::alias::{ContentType, tag_name};
use crate::playlist::output::channels::{CHANNEL_MORPH, SERIES_MORPH, only_unmatched_channels};
use crate::playlist::output::series::merged_series_condition;
use crate::playlist::output::{Kind, Playlist};

/// `XtreamCategoryService::CUSTOM_PLAYLIST_FALLBACK_ID_OFFSET`.
pub const CUSTOM_FALLBACK_OFFSET: i64 = 800_000_000;
/// `DynamicGroup::XTREAM_CATEGORY_ID_OFFSET`.
pub const DYNAMIC_GROUP_OFFSET: i64 = 900_000_000;

/// A category being built, with the key it sorts on.
struct Entry {
    id: String,
    name: String,
    sort: f64,
}

impl Entry {
    fn json(&self) -> Value {
        json!({ "category_id": self.id, "category_name": self.name, "parent_id": 0 })
    }
}

/// What a playlist's categories come from.
enum Source {
    /// A custom playlist (or an alias of one): its tags, then its channels' provider groups.
    Custom { custom_playlist_id: i64, tag_type: String },
    /// A standard playlist (or an alias of one): its own groups.
    Standard { playlist_id: i64 },
    /// A merged playlist (or an alias of one): its sources' groups.
    Merged { merged_playlist_id: i64 },
    /// An alias without a target.
    None,
}

fn source(playlist: &Playlist) -> Source {
    match (playlist.kind, playlist.alias.as_ref()) {
        (Kind::Custom, _) => Source::Custom {
            custom_playlist_id: playlist.id,
            tag_type: playlist.uuid.clone(),
        },
        (Kind::Standard, _) => Source::Standard {
            playlist_id: playlist.id,
        },
        (Kind::Merged, _) => Source::Merged {
            merged_playlist_id: playlist.id,
        },
        (Kind::Alias, Some(alias)) => {
            if let Some(id) = alias.playlist_id {
                Source::Standard { playlist_id: id }
            } else if let (Some(id), Some(uuid)) = (alias.custom_playlist_id, alias.custom_playlist_uuid.clone()) {
                Source::Custom {
                    custom_playlist_id: id,
                    tag_type: uuid,
                }
            } else if let Some(id) = alias.merged_playlist_id {
                Source::Merged { merged_playlist_id: id }
            } else {
                Source::None
            }
        }
        (Kind::Alias, None) => Source::None,
    }
}

/// `get_live_categories` / `get_vod_categories`.
pub async fn channel_categories(context: &Context, is_vod: bool) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return Ok(Reply::ok(if is_vod {
            json!([])
        } else {
            network_categories(playlist.id).await?
        }));
    }

    let content = if is_vod { ContentType::Vod } else { ContentType::Live };
    let alias_filter = playlist
        .alias
        .as_ref()
        .map(|alias| alias.allowed_names(content))
        .unwrap_or_default();
    let mut categories = match source(playlist) {
        Source::Custom {
            custom_playlist_id,
            tag_type,
        } => {
            let entries = custom_channel_categories(playlist, custom_playlist_id, &tag_type, is_vod).await?;
            filter_by_name(entries, &alias_filter)
        }
        Source::None => Vec::new(),
        _ => {
            let categories = group_categories(playlist, is_vod, &alias_filter).await?;
            if is_vod {
                prepend_dynamic_groups(playlist, categories, true, &alias_filter).await?
            } else {
                categories
            }
        }
    };
    if categories.is_empty() {
        categories.push(all());
    }
    Ok(Reply::ok(json!(categories)))
}

/// `get_series_categories`.
pub async fn series_categories(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        return Ok(Reply::ok(json!([])));
    }
    let alias_filter = playlist
        .alias
        .as_ref()
        .map(|alias| alias.allowed_names(ContentType::Series))
        .unwrap_or_default();
    let mut categories = match source(playlist) {
        Source::Custom {
            custom_playlist_id,
            tag_type,
        } => {
            let entries =
                custom_series_categories(playlist, custom_playlist_id, &format!("{tag_type}-category")).await?;
            filter_by_name(entries, &alias_filter)
        }
        Source::None => Vec::new(),
        _ => {
            let categories = sorted(provider_series_categories(playlist).await?);
            prepend_dynamic_groups(playlist, categories, false, &alias_filter).await?
        }
    };
    if categories.is_empty() {
        categories.push(all());
    }
    Ok(Reply::ok(json!(categories)))
}

/// The default category when there are none.
fn all() -> Value {
    json!({ "category_id": "all", "category_name": "All", "parent_id": 0 })
}

/// `sortAndStripSortKey()`: a stable sort on the sort key.
fn sorted(mut entries: Vec<Entry>) -> Vec<Value> {
    entries.sort_by(|left, right| left.sort.partial_cmp(&right.sort).unwrap_or(Ordering::Equal));
    entries.iter().map(Entry::json).collect()
}

/// `filterCategoriesByName()`: only the allowed names, when the alias has an allow-list.
fn filter_by_name(categories: Vec<Value>, allowed: &[String]) -> Vec<Value> {
    if allowed.is_empty() {
        return categories;
    }
    categories
        .into_iter()
        .filter(|category| {
            category
                .get("category_name")
                .and_then(Value::as_str)
                .is_some_and(|name| allowed.iter().any(|allowed| allowed == name))
        })
        .collect()
}

/// A group (or category) as the categories read it.
#[derive(Debug, Clone, db::FromRow)]
struct GroupRow {
    id: i64,
    name: Option<String>,
    name_internal: Option<String>,
    parent_id: Option<i64>,
    sort_order: Option<Decimal>,
}

impl GroupRow {
    fn name(&self) -> String {
        self.name.clone().unwrap_or_default()
    }

    /// The `numeric` sort order as PHP compares it.
    fn sort_order(&self) -> Option<f64> {
        self.sort_order.as_ref().and_then(Decimal::to_f64)
    }
}

/// The groups, every column selected as Eloquent selects them (the planner weighs row
/// width, and these lists keep the order rows come back in).
fn groups() -> Builder {
    db::table("groups").select(["groups.*"])
}

/// The channels-exist condition `groupCategories()` puts on a group (the channel table is
/// correlated through `group_column`).
async fn channel_constraint(
    playlist: &Playlist,
    group_column: &str,
    is_vod: bool,
    alias_filter: &[String],
    hides_unmatched: bool,
) -> laravel::Result<Condition> {
    let content = if is_vod { ContentType::Vod } else { ContentType::Live };
    let alias_condition = match playlist.alias.as_ref() {
        Some(alias) if alias.is_content_filtered(content) => Some(alias.content_condition(content).await?),
        Some(_) => None,
        None if !alias_filter.is_empty() => Some(col("group_internal").is_in(alias_filter.to_vec())),
        None => None,
    };
    let channels = db::table("channels")
        .filter(col(group_column).eq(col("channels.group_id")) & col("enabled").eq(true) & col("is_vod").eq(is_vod))
        .filter(alias_condition)
        .when(hides_unmatched, |query| query.filter(only_unmatched_channels()))
        .filter(col("channels.is_aio_failover_clone").eq(false));
    Ok(db::exists(channels))
}

/// `groupCategories()`: the playlist's groups with enabled channels of the type (directly or
/// through a merged child), each folded into its parent.
async fn group_categories(playlist: &Playlist, is_vod: bool, alias_filter: &[String]) -> laravel::Result<Vec<Value>> {
    let alias = playlist.alias.as_ref();
    let is_merged = matches!(source(playlist), Source::Merged { .. });
    let hides_unmatched = is_vod && is_merged;

    let owned = match source(playlist) {
        Source::Standard { playlist_id } => {
            groups().filter(col("groups.playlist_id").eq(playlist_id) & col("groups.playlist_id").is_not_null())
        }
        Source::Merged { merged_playlist_id } => groups()
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("groups.playlist_id")),
            )
            .add_select([col("merged_playlist_playlist.merged_playlist_id").alias("laravel_through_key")])
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(merged_playlist_id))
            // Only of the sources merged for this kind of channel
            .filter(
                col(if is_vod {
                    "merged_playlist_playlist.include_vod"
                } else {
                    "merged_playlist_playlist.include_live"
                })
                .eq(true),
            )
            .filter(alias.and_then(|alias| alias.merged_groups_condition())),
        _ => return Ok(Vec::new()),
    };
    // `whereHas('channels')` on the group or one of its children (Eloquent's alias for the
    // self-relation)
    let child = db::table("groups as laravel_reserved_0").filter(
        col("groups.id").eq(col("laravel_reserved_0.parent_id"))
            & channel_constraint(playlist, "laravel_reserved_0.id", is_vod, alias_filter, hides_unmatched).await?
            & col("laravel_reserved_0.deleted_at").is_null()
            & col("laravel_reserved_0.sports_only").eq(false),
    );
    let groups: Vec<GroupRow> = owned
        .filter(
            channel_constraint(playlist, "groups.id", is_vod, alias_filter, hides_unmatched).await? | db::exists(child),
        )
        .filter(col("groups.deleted_at").is_null())
        .when(!is_vod, |query| query.filter(col("groups.sports_only").eq(false)))
        .get()
        .await?;
    let parents = parent_groups(groups.iter().filter_map(|group| group.parent_id).collect()).await?;

    // An alias's custom live group order: names in order, the last of a repeated name winning
    let custom_order: Option<HashMap<String, usize>> = (!is_vod)
        .then(|| alias.and_then(|alias| alias.live_group_sort_order()))
        .flatten()
        .map(|order| {
            order
                .into_iter()
                .enumerate()
                .map(|(index, name)| (name, index))
                .collect()
        });
    let unmatched_offset = custom_order.as_ref().map_or(0, HashMap::len) as f64;

    let mut entries: Vec<Entry> = Vec::new();
    for group in groups {
        let parent = group.parent_id.and_then(|id| parents.get(&id));
        let id = group.parent_id.unwrap_or(group.id).to_string();
        let default_sort = parent
            .and_then(GroupRow::sort_order)
            .or_else(|| group.sort_order())
            .unwrap_or(999_999.0);
        let sort = match (&custom_order, group.name_internal.as_ref()) {
            (Some(order), Some(name)) if order.contains_key(name) => order[name] as f64,
            _ => unmatched_offset + default_sort,
        };
        if let Some(existing) = entries.iter_mut().find(|entry| entry.id == id) {
            existing.sort = existing.sort.min(sort);
            continue;
        }
        entries.push(Entry {
            id,
            name: parent.map_or_else(|| group.name(), GroupRow::name),
            sort,
        });
    }
    Ok(sorted(entries))
}

/// The groups' parents (`with('parent')`), by id.
async fn parent_groups(ids: Vec<i64>) -> laravel::Result<HashMap<i64, GroupRow>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(groups()
        .filter(col("groups.id").is_in(eager_ids(ids)) & col("groups.deleted_at").is_null())
        .get::<GroupRow>()
        .await?
        .into_iter()
        .map(|group| (group.id, group))
        .collect())
}

/// Ids as Eloquent eager loads them: unique and ascending.
fn eager_ids(ids: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The custom playlist's channels (`$playlist->channels()`), enabled and of the type, by id.
async fn custom_channel_ids(playlist: &Playlist, custom_playlist_id: i64, is_vod: bool) -> laravel::Result<Vec<i64>> {
    let alias_condition = match playlist.alias.as_ref() {
        Some(alias) => alias.channel_condition().await?,
        None => None,
    };
    db::table("channels")
        .join(
            "channel_custom_playlist",
            col("channels.id").eq(col("channel_custom_playlist.channel_id")),
        )
        .left_join("groups", col("channels.group_id").eq(col("groups.id")))
        .filter(col("channel_custom_playlist.custom_playlist_id").eq(custom_playlist_id))
        .filter(alias_condition)
        .when(!is_vod, |query| {
            query.filter(col("groups.sports_only").is_null() | col("groups.sports_only").eq(false))
        })
        .filter(
            col("channels.enabled").eq(true)
                & col("channels.is_vod").eq(is_vod)
                & col("channels.is_aio_failover_clone").eq(false),
        )
        .pluck::<i64>("channels.id")
        .await
}

/// The custom playlist's series (`$playlist->series()`), enabled, by id.
async fn custom_series_ids(playlist: &Playlist, custom_playlist_id: i64) -> laravel::Result<Vec<i64>> {
    let alias_condition = match playlist.alias.as_ref() {
        Some(alias) => alias.series_condition().await?,
        None => None,
    };
    db::table("series")
        .join(
            "series_custom_playlist",
            col("series.id").eq(col("series_custom_playlist.series_id")),
        )
        .filter(col("series_custom_playlist.custom_playlist_id").eq(custom_playlist_id))
        .filter(alias_condition)
        .filter(col("enabled").eq(true))
        .pluck::<i64>("series.id")
        .await
}

/// A custom playlist's live or VOD categories: its tags on those channels (by tag order),
/// then the provider groups of its untagged channels.
async fn custom_channel_categories(
    playlist: &Playlist,
    custom_playlist_id: i64,
    tag_type: &str,
    is_vod: bool,
) -> laravel::Result<Vec<Value>> {
    let channel_ids = custom_channel_ids(playlist, custom_playlist_id, is_vod).await?;
    let entries = tag_entries(custom_playlist_id, tag_type, CHANNEL_MORPH, &channel_ids).await?;
    let tagged = tagged_ids("channels", CHANNEL_MORPH, tag_type, &channel_ids, true).await?;
    let untagged: Vec<i64> = channel_ids.into_iter().filter(|id| !tagged.contains(id)).collect();
    let fallback = if untagged.is_empty() {
        Vec::new()
    } else {
        fallback_rows("groups", "group_id", "channels", &untagged, true).await?
    };
    Ok(finish_custom(entries, fallback))
}

/// A custom playlist's series categories: its category tags on those series, then the
/// provider categories of its untagged series.
async fn custom_series_categories(
    playlist: &Playlist,
    custom_playlist_id: i64,
    tag_type: &str,
) -> laravel::Result<Vec<Value>> {
    let series_ids = custom_series_ids(playlist, custom_playlist_id).await?;
    let entries = tag_entries(custom_playlist_id, tag_type, SERIES_MORPH, &series_ids).await?;
    let tagged = tagged_ids("series", SERIES_MORPH, tag_type, &series_ids, false).await?;
    let untagged: Vec<i64> = series_ids.into_iter().filter(|id| !tagged.contains(id)).collect();
    let fallback = if untagged.is_empty() {
        Vec::new()
    } else {
        fallback_rows("categories", "category_id", "series", &untagged, false).await?
    };
    Ok(finish_custom(entries, fallback))
}

/// The custom playlist's tags of this type carried by the items (`groupTags()` /
/// `categoryTags()`), sorted by their order (`sortBy('order_column')`).
async fn tag_entries(
    custom_playlist_id: i64,
    tag_type: &str,
    morph: &str,
    item_ids: &[i64],
) -> laravel::Result<Vec<Entry>> {
    let carried = db::table("taggables")
        .select(["tag_id"])
        .filter(col("taggable_type").eq(morph) & col("taggable_id").is_in(item_ids.to_vec()));
    // Every column, as `groupTags()` selects them (row width can change the order rows come
    // back in, which ties keep)
    let rows = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .select([
            col("tags.*").into(),
            col("taggables.taggable_id").alias("pivot_taggable_id"),
            col("taggables.tag_id").alias("pivot_tag_id"),
            col("taggables.taggable_type").alias("pivot_taggable_type"),
        ] as [Selection; 4])
        .filter(
            col("taggables.taggable_id").eq(custom_playlist_id)
                & col("taggables.taggable_type").eq("custom_playlist")
                & col("type").eq(tag_type)
                & col("id").is_in(carried),
        )
        .get::<TagRow>()
        .await?;
    let mut tags: Vec<(i64, Value, Option<i64>)> = rows
        .into_iter()
        .map(|tag| (tag.id, tag.name.unwrap_or(Value::Null), tag.order_column.map(i64::from)))
        .collect();
    // PHP compares null with an integer as booleans
    tags.sort_by(|left, right| php_compare_order(left.2, right.2));
    Ok(tags
        .into_iter()
        .map(|(id, name, order)| Entry {
            id: id.to_string(),
            name: tag_name(&name),
            sort: order.map_or(999_999.0, |order| order as f64),
        })
        .collect())
}

/// A tag as the categories read it.
#[derive(db::FromRow)]
struct TagRow {
    id: i64,
    name: Option<Value>,
    order_column: Option<i32>,
}

/// `<=>` between two nullable integers, as PHP 8 compares them.
fn php_compare_order(left: Option<i64>, right: Option<i64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (None, None) => Ordering::Equal,
        (None, Some(right)) => false.cmp(&(right != 0)),
        (Some(left), None) => (left != 0).cmp(&false),
    }
}

/// The items carrying a tag of this type.
async fn tagged_ids(
    table: &str,
    morph: &str,
    tag_type: &str,
    item_ids: &[i64],
    is_channel: bool,
) -> laravel::Result<Vec<i64>> {
    if item_ids.is_empty() {
        return Ok(Vec::new());
    }
    let tagged = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(
            col(format!("{table}.id").as_str()).eq(col("taggables.taggable_id"))
                & col("taggables.taggable_type").eq(morph)
                & col("type").eq(tag_type),
        );
    db::table(table)
        .filter(col("id").is_in(item_ids.to_vec()) & db::exists(tagged))
        .when(is_channel, |query| {
            query.filter(col("channels.is_aio_failover_clone").eq(false))
        })
        .pluck::<i64>("id")
        .await
}

/// The provider groups (or categories) of the untagged items, by their sort order.
async fn fallback_rows(
    table: &str,
    column: &str,
    item_table: &str,
    item_ids: &[i64],
    soft_deletes: bool,
) -> laravel::Result<Vec<(i64, String, Option<f64>)>> {
    let used = db::table(item_table)
        .select([column])
        .filter(col("id").is_in(item_ids.to_vec()) & col(column).is_not_null());
    let rows = db::table(table)
        .filter(col("id").is_in(used))
        .when(soft_deletes, |query| {
            query.filter(col(format!("{table}.deleted_at").as_str()).is_null())
        })
        .order_by(col("sort_order").asc())
        .get::<CategoryRow>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.id, row.name(), row.sort_order()))
        .collect())
}

/// The tags, then each fallback row not already listed, stably sorted by their order.
fn finish_custom(mut entries: Vec<Entry>, fallback: Vec<(i64, String, Option<f64>)>) -> Vec<Value> {
    for (id, name, sort) in fallback {
        let fallback_id = (CUSTOM_FALLBACK_OFFSET + id).to_string();
        if !entries.iter().any(|entry| entry.id == fallback_id) {
            entries.push(Entry {
                id: fallback_id,
                name,
                sort: sort.unwrap_or(999_999.0),
            });
        }
    }
    sorted(entries)
}

/// `seriesCategories()`: the categories of the playlist's enabled series (each folded into
/// its parent), first seen first.
async fn provider_series_categories(playlist: &Playlist) -> laravel::Result<Vec<Entry>> {
    let series = db::table("series").select(["series.category_id"]);
    let owned = match (source(playlist), playlist.kind) {
        (Source::Standard { playlist_id }, Kind::Standard) => {
            series.filter(col("series.playlist_id").eq(playlist_id) & col("series.playlist_id").is_not_null())
        }
        (Source::Standard { playlist_id }, _) => series
            .join("playlists", col("playlists.id").eq(col("series.playlist_id")))
            .filter(col("playlists.id").eq(playlist_id)),
        (Source::Merged { merged_playlist_id }, _) => series
            .join(
                "merged_playlist_playlist",
                col("merged_playlist_playlist.playlist_id").eq(col("series.playlist_id")),
            )
            .filter(col("merged_playlist_playlist.merged_playlist_id").eq(merged_playlist_id))
            .filter(merged_series_condition()),
        _ => return Ok(Vec::new()),
    };
    let alias_condition = match playlist.alias.as_ref() {
        Some(alias) => alias.series_condition().await?,
        None => None,
    };
    let category_ids: Vec<Option<i64>> = owned
        .filter(alias_condition)
        .filter(col("enabled").eq(true))
        .pluck::<Option<i64>>("series.category_id")
        .await?;
    let categories = categories_by_id(category_ids.iter().flatten().copied().collect()).await?;
    let parents = categories_by_id(categories.values().filter_map(|category| category.parent_id).collect()).await?;

    let mut entries: Vec<Entry> = Vec::new();
    for category_id in category_ids.into_iter().flatten() {
        let Some(category) = categories.get(&category_id) else {
            continue;
        };
        let parent = category.parent_id.and_then(|id| parents.get(&id));
        let id = category.parent_id.unwrap_or(category.id).to_string();
        if entries.iter().any(|entry| entry.id == id) {
            continue;
        }
        entries.push(Entry {
            id,
            name: parent.map_or_else(|| category.name(), CategoryRow::name),
            sort: parent
                .and_then(CategoryRow::sort_order)
                .or_else(|| category.sort_order())
                .unwrap_or(999_999.0),
        });
    }
    Ok(entries)
}

/// A series category as `seriesCategories()` reads it.
#[derive(db::FromRow)]
struct CategoryRow {
    id: i64,
    name: Option<String>,
    parent_id: Option<i64>,
    sort_order: Option<Decimal>,
}

impl CategoryRow {
    fn name(&self) -> String {
        self.name.clone().unwrap_or_default()
    }

    /// The `numeric` sort order as PHP compares it.
    fn sort_order(&self) -> Option<f64> {
        self.sort_order.as_ref().and_then(Decimal::to_f64)
    }
}

async fn categories_by_id(ids: Vec<i64>) -> laravel::Result<HashMap<i64, CategoryRow>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = db::table("categories")
        .filter(col("categories.id").is_in(eager_ids(ids)))
        .get::<CategoryRow>()
        .await?;
    Ok(rows.into_iter().map(|category| (category.id, category)).collect())
}

/// `prependDynamicGroups()`: the source playlist's TMDB dynamic groups first, unless the
/// alias narrows the type.
async fn prepend_dynamic_groups(
    playlist: &Playlist,
    categories: Vec<Value>,
    is_vod: bool,
    alias_filter: &[String],
) -> laravel::Result<Vec<Value>> {
    let source_id = match (playlist.kind, playlist.alias.as_ref()) {
        (Kind::Standard, _) => Some(playlist.id),
        (Kind::Alias, Some(alias)) => alias.playlist_id,
        _ => None,
    };
    let content = if is_vod { ContentType::Vod } else { ContentType::Series };
    let filters_alias = playlist
        .alias
        .as_ref()
        .is_some_and(|alias| alias.is_content_filtered(content));
    let Some(source_id) = source_id.filter(|_| alias_filter.is_empty() && !filters_alias) else {
        return Ok(categories);
    };
    let mut dynamic = dynamic_categories(source_id, is_vod).await?;
    dynamic.extend(categories);
    Ok(dynamic)
}

/// `dynamicCategories()`: the enabled dynamic groups with an enabled member, by sort order.
pub async fn dynamic_categories(source_playlist_id: i64, is_vod: bool) -> laravel::Result<Vec<Value>> {
    let (table, morph) = if is_vod {
        ("channels", CHANNEL_MORPH)
    } else {
        ("series", SERIES_MORPH)
    };
    let members = db::table(table)
        .join(
            "dynamic_group_items",
            col(format!("{table}.id").as_str()).eq(col("dynamic_group_items.item_id")),
        )
        .filter(
            col("dynamic_groups.id").eq(col("dynamic_group_items.dynamic_group_id"))
                & col("dynamic_group_items.item_type").eq(morph)
                & col("enabled").eq(true),
        )
        .when(is_vod, |query| {
            query.filter(col("channels.is_aio_failover_clone").eq(false))
        });
    let groups = db::table("dynamic_groups")
        .filter(
            col("playlist_id").eq(source_playlist_id)
                & col("type").eq(if is_vod { "vod" } else { "series" })
                & col("enabled").eq(true)
                & db::exists(members),
        )
        .order_by(col("sort_order").asc())
        .get::<IdName>()
        .await?;
    Ok(groups
        .into_iter()
        .map(|IdName { id, name }| {
            json!({
                "category_id": (DYNAMIC_GROUP_OFFSET + id).to_string(),
                "category_name": name,
                "parent_id": 0,
            })
        })
        .collect())
}

/// A row's id and name.
#[derive(db::FromRow)]
struct IdName {
    id: i64,
    name: Option<String>,
}

/// `getNetworkLiveCategories()`: one category per network group name that has a group row.
async fn network_categories(playlist_id: i64) -> laravel::Result<Value> {
    let group_names = db::table("networks")
        .filter(
            col("networks.network_playlist_id").eq(playlist_id)
                & col("networks.network_playlist_id").is_not_null()
                & col("enabled").eq(true),
        )
        .order_by(col("channel_number").asc())
        .get::<GroupName>()
        .await?;
    let mut names: Vec<String> = Vec::new();
    for GroupName { group_name } in group_names {
        let name = group_name
            .filter(|name| !name.is_empty() && name != "0")
            .unwrap_or_else(|| "Networks".into());
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Ok(json!([]));
    }

    let group_ids = network_category_map(playlist_id, &names).await?;
    Ok(json!(
        names
            .iter()
            .filter_map(|name| group_ids
                .get(name)
                .map(|id| json!({ "category_id": id, "category_name": name, "parent_id": 0 })))
            .collect::<Vec<_>>()
    ))
}

/// A network's group name.
#[derive(db::FromRow)]
struct GroupName {
    group_name: Option<String>,
}

/// `buildNetworkCategoryMap()`: each network group name's group id (`pluck('id', 'name')`,
/// the last row of a repeated name winning).
pub async fn network_category_map(playlist_id: i64, names: &[String]) -> laravel::Result<HashMap<String, i64>> {
    let mut group_ids: HashMap<String, i64> = HashMap::new();
    if names.is_empty() {
        return Ok(group_ids);
    }
    let rows = db::table("groups")
        .select(["id", "name"])
        .filter(
            col("groups.playlist_id").eq(playlist_id)
                & col("groups.playlist_id").is_not_null()
                & col("name").is_in(names.to_vec())
                & col("groups.deleted_at").is_null(),
        )
        .get::<(i64, Option<String>)>()
        .await?;
    for (id, name) in rows {
        group_ids.insert(name.unwrap_or_default(), id);
    }
    Ok(group_ids)
}
