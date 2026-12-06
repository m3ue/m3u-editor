//! `get_live_categories`, `get_vod_categories` and `get_series_categories`
//! (`XtreamCategoryService`).
//!
//! Raw SQL: these lists come out in the order PostgreSQL returns the editor's unordered
//! Eloquent queries, then stably sorted, so ties keep that order. The statements keep the
//! editor's text so they plan (and return rows) the same way.

use std::cmp::Ordering;
use std::collections::HashMap;

use laravel::db::sqlx::Row;
use serde_json::{Value, json};

use super::{Context, Reply};
use crate::playlist::output::alias::{ContentType, tag_name};
use crate::playlist::output::channels::{CHANNEL_MORPH, SERIES_MORPH, Sql, only_unmatched_channels};
use crate::playlist::output::series::merged_series_rules;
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

#[derive(Debug, Clone)]
struct GroupRow {
    id: i64,
    name: String,
    name_internal: Option<String>,
    parent_id: Option<i64>,
    sort_order: Option<f64>,
}

impl GroupRow {
    fn from_row(row: &laravel::db::sqlx::postgres::PgRow) -> Result<Self, laravel::db::sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            name_internal: row.try_get("name_internal")?,
            parent_id: row.try_get("parent_id")?,
            sort_order: numeric(row, "sort_order")?,
        })
    }
}

/// A `numeric` column as PHP compares it (selected again as `{column}_float`).
fn numeric(row: &laravel::db::sqlx::postgres::PgRow, column: &str) -> Result<Option<f64>, laravel::db::sqlx::Error> {
    row.try_get::<Option<f64>, _>(format!("{column}_float").as_str())
}

/// The channels-exist condition `groupCategories()` puts on a group (the channel table is
/// correlated through `group_column`).
async fn channel_constraint(
    sql: &mut Sql,
    playlist: &Playlist,
    group_column: &str,
    is_vod: bool,
    alias_filter: &[String],
    hides_unmatched: bool,
) -> laravel::Result<()> {
    sql.push(&format!(
        "exists (select * from \"channels\" where {group_column} = \"channels\".\"group_id\" and \"enabled\" = "
    ))
    .bool(true)
    .push(" and \"is_vod\" = ")
    .bool(is_vod);
    let content = if is_vod { ContentType::Vod } else { ContentType::Live };
    match playlist.alias.as_ref() {
        Some(alias) if alias.is_content_filtered(content) => {
            sql.push(" and (");
            alias.content_filter_clause(sql, content).await?;
            sql.push(")");
        }
        Some(_) => {}
        None if !alias_filter.is_empty() => {
            sql.push(" and ");
            sql.in_texts("\"group_internal\"", alias_filter);
        }
        None => {}
    }
    if hides_unmatched {
        sql.push(" and ").condition(only_unmatched_channels())?;
    }
    sql.push(" and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false)
        .push(")");
    Ok(())
}

/// `groupCategories()`: the playlist's groups with enabled channels of the type (directly or
/// through a merged child), each folded into its parent.
async fn group_categories(playlist: &Playlist, is_vod: bool, alias_filter: &[String]) -> laravel::Result<Vec<Value>> {
    let alias = playlist.alias.as_ref();
    let is_merged = matches!(source(playlist), Source::Merged { .. });
    let hides_unmatched = is_vod && is_merged;

    let mut sql = Sql::default();
    match source(playlist) {
        Source::Standard { playlist_id } => {
            sql.push("select *, \"groups\".\"sort_order\"::float8 as \"sort_order_float\" from \"groups\" where \"groups\".\"playlist_id\" = ")
                .int(playlist_id)
                .push(" and \"groups\".\"playlist_id\" is not null");
        }
        Source::Merged { merged_playlist_id } => {
            sql.push("select \"groups\".*, \"merged_playlist_playlist\".\"merged_playlist_id\" as \"laravel_through_key\", \"groups\".\"sort_order\"::float8 as \"sort_order_float\" from \"groups\" inner join \"merged_playlist_playlist\" on \"merged_playlist_playlist\".\"playlist_id\" = \"groups\".\"playlist_id\" where \"merged_playlist_playlist\".\"merged_playlist_id\" = ")
                .int(merged_playlist_id);
            if let Some(alias) = alias {
                alias.merged_groups_filter(&mut sql)?;
            }
        }
        _ => return Ok(Vec::new()),
    }
    sql.push(" and (");
    channel_constraint(
        &mut sql,
        playlist,
        "\"groups\".\"id\"",
        is_vod,
        alias_filter,
        hides_unmatched,
    )
    .await?;
    sql.push(" or exists (select * from \"groups\" as \"laravel_reserved_0\" where \"groups\".\"id\" = \"laravel_reserved_0\".\"parent_id\" and ");
    channel_constraint(
        &mut sql,
        playlist,
        "\"laravel_reserved_0\".\"id\"",
        is_vod,
        alias_filter,
        hides_unmatched,
    )
    .await?;
    sql.push(" and \"laravel_reserved_0\".\"deleted_at\" is null)) and \"groups\".\"deleted_at\" is null");

    let groups: Vec<GroupRow> = sql
        .fetch_all()
        .await?
        .iter()
        .map(GroupRow::from_row)
        .collect::<Result<_, _>>()?;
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
            .and_then(|parent| parent.sort_order)
            .or(group.sort_order)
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
            name: parent.map_or_else(|| group.name.clone(), |parent| parent.name.clone()),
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
    let mut sql = Sql::default();
    sql.push(&format!(
        "select *, \"groups\".\"sort_order\"::float8 as \"sort_order_float\" from \"groups\" where \"groups\".\"id\" in ({}) and \"groups\".\"deleted_at\" is null",
        eager_ids(ids)
    ));
    Ok(sql
        .fetch_all()
        .await?
        .iter()
        .map(GroupRow::from_row)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|group| (group.id, group))
        .collect())
}

/// Ids as Eloquent eager loads them: unique and ascending, inlined.
fn eager_ids(ids: impl IntoIterator<Item = i64>) -> String {
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
}

/// The custom playlist's channels (`$playlist->channels()`), enabled and of the type, by id.
async fn custom_channel_ids(playlist: &Playlist, custom_playlist_id: i64, is_vod: bool) -> laravel::Result<Vec<i64>> {
    let mut sql = Sql::default();
    sql.push("select \"id\" from \"channels\" inner join \"channel_custom_playlist\" on \"channels\".\"id\" = \"channel_custom_playlist\".\"channel_id\" where \"channel_custom_playlist\".\"custom_playlist_id\" = ")
        .int(custom_playlist_id);
    if let Some(alias) = playlist.alias.as_ref() {
        alias.channel_filters(&mut sql).await?;
    }
    sql.push(" and \"enabled\" = ")
        .bool(true)
        .push(" and \"is_vod\" = ")
        .bool(is_vod)
        .push(" and \"channels\".\"is_aio_failover_clone\" = ")
        .bool(false);
    ids(sql).await
}

/// The custom playlist's series (`$playlist->series()`), enabled, by id.
async fn custom_series_ids(playlist: &Playlist, custom_playlist_id: i64) -> laravel::Result<Vec<i64>> {
    let mut sql = Sql::default();
    sql.push("select \"id\" from \"series\" inner join \"series_custom_playlist\" on \"series\".\"id\" = \"series_custom_playlist\".\"series_id\" where \"series_custom_playlist\".\"custom_playlist_id\" = ")
        .int(custom_playlist_id);
    if let Some(alias) = playlist.alias.as_ref() {
        alias.series_filters(&mut sql).await?;
    }
    sql.push(" and \"enabled\" = ").bool(true);
    ids(sql).await
}

async fn ids(sql: Sql) -> laravel::Result<Vec<i64>> {
    Ok(sql
        .fetch_all()
        .await?
        .iter()
        .map(|row| row.try_get::<i64, _>(0))
        .collect::<Result<_, _>>()?)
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
    let mut sql = Sql::default();
    sql.push("select \"tags\".*, \"taggables\".\"taggable_id\" as \"pivot_taggable_id\", \"taggables\".\"tag_id\" as \"pivot_tag_id\", \"taggables\".\"taggable_type\" as \"pivot_taggable_type\" from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"taggables\".\"taggable_id\" = ")
        .int(custom_playlist_id)
        .push(" and \"taggables\".\"taggable_type\" = ")
        .text("custom_playlist")
        .push(" and \"type\" = ")
        .text(tag_type)
        .push(" and \"id\" in (select \"tag_id\" from \"taggables\" where \"taggable_type\" = ")
        .text(morph)
        .push(" and ");
    sql.in_ints("\"taggable_id\"", item_ids);
    sql.push(")");

    let mut tags: Vec<(i64, Value, Option<i64>)> = Vec::new();
    for row in sql.fetch_all().await? {
        tags.push((
            row.try_get("id")?,
            row.try_get::<Option<Value>, _>("name")?.unwrap_or(Value::Null),
            row.try_get::<Option<i32>, _>("order_column")?.map(i64::from),
        ));
    }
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
    let mut sql = Sql::default();
    sql.push(&format!("select \"id\" from \"{table}\" where "));
    sql.in_ints("\"id\"", item_ids);
    sql.push(&format!(
        " and exists (select * from \"tags\" inner join \"taggables\" on \"tags\".\"id\" = \"taggables\".\"tag_id\" where \"{table}\".\"id\" = \"taggables\".\"taggable_id\" and \"taggables\".\"taggable_type\" = "
    ))
    .text(morph)
    .push(" and \"type\" = ")
    .text(tag_type)
    .push(")");
    if is_channel {
        sql.push(" and \"channels\".\"is_aio_failover_clone\" = ").bool(false);
    }
    ids(sql).await
}

/// The provider groups (or categories) of the untagged items, by their sort order.
async fn fallback_rows(
    table: &str,
    column: &str,
    item_table: &str,
    item_ids: &[i64],
    soft_deletes: bool,
) -> laravel::Result<Vec<(i64, String, Option<f64>)>> {
    let mut sql = Sql::default();
    sql.push(&format!(
        "select *, \"{table}\".\"sort_order\"::float8 as \"sort_order_float\" from \"{table}\" where \"id\" in (select \"{column}\" from \"{item_table}\" where "
    ));
    sql.in_ints("\"id\"", item_ids);
    sql.push(&format!(" and \"{column}\" is not null)"));
    if soft_deletes {
        sql.push(&format!(" and \"{table}\".\"deleted_at\" is null"));
    }
    sql.push(" order by \"sort_order\" asc");
    let mut rows = Vec::new();
    for row in sql.fetch_all().await? {
        rows.push((
            row.try_get("id")?,
            row.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            numeric(&row, "sort_order")?,
        ));
    }
    Ok(rows)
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
    let mut sql = Sql::default();
    match (source(playlist), playlist.kind) {
        (Source::Standard { playlist_id }, Kind::Standard) => {
            sql.push("select \"series\".\"category_id\" from \"series\" where \"series\".\"playlist_id\" = ")
                .int(playlist_id)
                .push(" and \"series\".\"playlist_id\" is not null");
        }
        (Source::Standard { playlist_id }, _) => {
            sql.push("select \"series\".\"category_id\" from \"series\" inner join \"playlists\" on \"playlists\".\"id\" = \"series\".\"playlist_id\" where \"playlists\".\"id\" = ")
                .int(playlist_id);
        }
        (Source::Merged { merged_playlist_id }, _) => {
            sql.push("select \"series\".\"category_id\" from \"series\" inner join \"merged_playlist_playlist\" on \"merged_playlist_playlist\".\"playlist_id\" = \"series\".\"playlist_id\" where \"merged_playlist_playlist\".\"merged_playlist_id\" = ")
                .int(merged_playlist_id);
            merged_series_rules(&mut sql);
        }
        _ => return Ok(Vec::new()),
    }
    if let Some(alias) = playlist.alias.as_ref() {
        alias.series_filters(&mut sql).await?;
    }
    sql.push(" and \"enabled\" = ").bool(true);

    let mut category_ids: Vec<Option<i64>> = Vec::new();
    for row in sql.fetch_all().await? {
        category_ids.push(row.try_get("category_id")?);
    }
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
            name: parent.map_or_else(|| category.name.clone(), |parent| parent.name.clone()),
            sort: parent
                .and_then(|parent| parent.sort_order)
                .or(category.sort_order)
                .unwrap_or(999_999.0),
        });
    }
    Ok(entries)
}

struct CategoryRow {
    id: i64,
    name: String,
    parent_id: Option<i64>,
    sort_order: Option<f64>,
}

async fn categories_by_id(ids: Vec<i64>) -> laravel::Result<HashMap<i64, CategoryRow>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut sql = Sql::default();
    sql.push(&format!(
        "select *, \"categories\".\"sort_order\"::float8 as \"sort_order_float\" from \"categories\" where \"categories\".\"id\" in ({})",
        eager_ids(ids)
    ));
    let mut categories = HashMap::new();
    for row in sql.fetch_all().await? {
        let category = CategoryRow {
            id: row.try_get("id")?,
            name: row.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            parent_id: row.try_get("parent_id")?,
            sort_order: numeric(&row, "sort_order")?,
        };
        categories.insert(category.id, category);
    }
    Ok(categories)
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
    let mut sql = Sql::default();
    sql.push("select * from \"dynamic_groups\" where \"playlist_id\" = ")
        .int(source_playlist_id)
        .push(" and \"type\" = ")
        .text(if is_vod { "vod" } else { "series" })
        .push(" and \"enabled\" = ")
        .bool(true)
        .push(&format!(
            " and exists (select * from \"{table}\" inner join \"dynamic_group_items\" on \"{table}\".\"id\" = \"dynamic_group_items\".\"item_id\" where \"dynamic_groups\".\"id\" = \"dynamic_group_items\".\"dynamic_group_id\" and \"dynamic_group_items\".\"item_type\" = "
        ))
        .text(morph)
        .push(" and \"enabled\" = ")
        .bool(true);
    if is_vod {
        sql.push(" and \"channels\".\"is_aio_failover_clone\" = ").bool(false);
    }
    sql.push(") order by \"sort_order\" asc");
    let mut categories = Vec::new();
    for row in sql.fetch_all().await? {
        let id: i64 = row.try_get("id")?;
        categories.push(json!({
            "category_id": (DYNAMIC_GROUP_OFFSET + id).to_string(),
            "category_name": row.try_get::<Option<String>, _>("name")?,
            "parent_id": 0,
        }));
    }
    Ok(categories)
}

/// `getNetworkLiveCategories()`: one category per network group name that has a group row.
async fn network_categories(playlist_id: i64) -> laravel::Result<Value> {
    let mut sql = Sql::default();
    sql.push("select * from \"networks\" where \"networks\".\"network_playlist_id\" = ")
        .int(playlist_id)
        .push(" and \"networks\".\"network_playlist_id\" is not null and \"enabled\" = ")
        .bool(true)
        .push(" order by \"channel_number\" asc");
    let mut names: Vec<String> = Vec::new();
    for row in sql.fetch_all().await? {
        let name = row
            .try_get::<Option<String>, _>("group_name")?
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

/// `buildNetworkCategoryMap()`: each network group name's group id (`pluck('id', 'name')`,
/// the last row of a repeated name winning).
pub async fn network_category_map(playlist_id: i64, names: &[String]) -> laravel::Result<HashMap<String, i64>> {
    let mut group_ids: HashMap<String, i64> = HashMap::new();
    if names.is_empty() {
        return Ok(group_ids);
    }
    let mut sql = Sql::default();
    sql.push("select \"id\", \"name\" from \"groups\" where \"groups\".\"playlist_id\" = ")
        .int(playlist_id)
        .push(" and \"groups\".\"playlist_id\" is not null and ");
    sql.in_texts("\"name\"", names);
    sql.push(" and \"groups\".\"deleted_at\" is null");
    for row in sql.fetch_all().await? {
        group_ids.insert(
            row.try_get::<Option<String>, _>("name")?.unwrap_or_default(),
            row.try_get("id")?,
        );
    }
    Ok(group_ids)
}
