//! Adding groups and categories to a bouquet (`AddGroupsToBouquet`), shared by the panel API
//! and the UI.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use crate::models::Bouquet;
use crate::playlist::output::alias::{names_by_playlist, selection_names, selection_pairs};
use crate::playlist::output::channels::{CHANNEL_MORPH, SERIES_MORPH};
use crate::support::strings;

/// A group or category to add: its playlist and its stable name (`name_internal ?? name`).
pub struct Named {
    pub playlist_id: Option<i64>,
    pub name: Option<String>,
}

/// What adding to a bouquet did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// Not the user's, or a bouquet without a playlist.
    NotFound,
    /// The records aren't all on the bouquet's playlist.
    Mismatch,
    /// The bouquet's selections aren't the shape the editor writes.
    Malformed,
    Added {
        added: i64,
        existing: i64,
    },
}

/// `AddGroupsToBouquet`: merges the records' stable names into the user's bouquet's
/// selections (`selected_groups`, `selected_vod_groups` or `selected_categories` for `live`,
/// `vod` or `category`), once the records are all on the bouquet's playlist. The bouquet's row
/// stays locked from reading its selections to writing them, so two additions at once both
/// land instead of the later one writing over the earlier (#1936).
pub async fn add(
    user_id: i64,
    bouquet_id: i64,
    kind: &str,
    records: Vec<Named>,
    now: Timestamp,
) -> laravel::Result<Added> {
    let (added, changed) = db::transaction(async |_| merge(user_id, bouquet_id, kind, records, now).await).await?;
    if changed {
        clear_alias_epg_caches(bouquet_id).await?;
    }
    Ok(added)
}

/// `add`'s merge, in its transaction: the outcome, and whether the selections changed.
async fn merge(
    user_id: i64,
    bouquet_id: i64,
    kind: &str,
    records: Vec<Named>,
    now: Timestamp,
) -> laravel::Result<(Added, bool)> {
    let bouquet = Bouquet::query()
        .filter(Bouquet::user_id.eq(user_id) & Bouquet::id.eq(bouquet_id))
        .lock_for_update()
        .first()
        .await?;
    let Some(mut bouquet) = bouquet.filter(|bouquet| bouquet.playlist_id.is_some()) else {
        return Ok((Added::NotFound, false));
    };

    let mut playlists: Vec<Option<i64>> = Vec::new();
    for record in &records {
        if !playlists.contains(&record.playlist_id) {
            playlists.push(record.playlist_id);
        }
    }
    if playlists.len() != 1 || playlists[0].unwrap_or(0) != bouquet.playlist_id.unwrap_or(0) {
        return Ok((Added::Mismatch, false));
    }

    let key = match kind {
        "vod" => "selected_vod_groups",
        "category" => "selected_categories",
        _ => "selected_groups",
    };

    // `->filter()->unique()`: drops PHP-falsy names, keeps each name's first occurrence
    let mut names: Vec<String> = Vec::new();
    for record in records {
        if let Some(name) = record.name.filter(|name| !strings::falsy(name))
            && !names.contains(&name)
        {
            names.push(name);
        }
    }

    // `$bouquet->group_selections ?? []`
    let mut selections = match &bouquet.group_selections {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Array(list)) if list.is_empty() => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Ok((Added::Malformed, false)),
    };
    let current: Vec<String> = match selections.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => match list
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<_>>()
        {
            Some(current) => current,
            None => return Ok((Added::Malformed, false)),
        },
        Some(_) => return Ok((Added::Malformed, false)),
    };

    // `array_values(array_unique(array_merge($current, $names)))`
    let mut updated: Vec<String> = Vec::new();
    for name in current.iter().chain(&names) {
        if !updated.contains(name) {
            updated.push(name.clone());
        }
    }
    let added = updated.len() as i64 - current.len() as i64;
    selections.insert(key.into(), json!(updated));

    let selections = Value::Object(selections);
    let changed = bouquet.group_selections.as_ref() != Some(&selections);
    if changed {
        bouquet
            .update()
            .group_selections(Some(selections))
            .updated_at(Some(now))
            .await?;
    }

    Ok((
        Added::Added {
            added,
            existing: names.len() as i64 - added,
        },
        changed,
    ))
}

/// The `Bouquet::updated` hook: attached aliases' cached EPG files were generated against the
/// old selection (`EpgCacheService::clearPlaylistEpgCacheFile()`).
pub async fn clear_alias_epg_caches(bouquet_id: i64) -> laravel::Result<()> {
    let aliases: Vec<i64> = db::table("bouquet_playlist_alias")
        .filter(col("bouquet_id").eq(bouquet_id))
        .pluck("playlist_alias_id")
        .await?;
    for alias in aliases {
        crate::playlist::output::epg::bulk_delete_cache_files(&[("playlist_aliases", &[alias])]).await?;
    }
    Ok(())
}

/// The user's bouquets on a playlist, labeled "name (playlist)" (`getAddToBouquetSchema()`).
pub async fn choices(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    let bouquets = Bouquet::query()
        .filter(Bouquet::user_id.eq(user_id) & Bouquet::playlist_id.is_not_null())
        .order_by(Bouquet::name.asc())
        .get()
        .await?;
    let playlist_ids: Vec<i64> = bouquets.iter().filter_map(|bouquet| bouquet.playlist_id).collect();
    let playlists: std::collections::HashMap<i64, String> = crate::models::Playlist::query()
        .filter(crate::models::Playlist::id.is_in(playlist_ids))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id, playlist.name))
        .collect();
    Ok(bouquets
        .into_iter()
        .map(|bouquet| {
            let playlist = bouquet
                .playlist_id
                .and_then(|id| playlists.get(&id).cloned())
                .unwrap_or_else(|| "N/A".to_owned());
            (bouquet.id.to_string(), format!("{} ({playlist})", bouquet.name))
        })
        .collect())
}

/// `Bouquet::staleSelectionNames()`: the saved names that no longer resolve to a selectable
/// group or category on the bouquet's target. `None` when the saved selections aren't lists.
pub async fn stale_names(bouquet: &Bouquet) -> laravel::Result<Option<Vec<String>>> {
    let Some(selections) = selections_of(bouquet) else {
        return Ok(None);
    };
    let merged = bouquet.merged_playlist_id.is_some_and(|id| id != 0);
    let Some(stale) = stale_selections(bouquet, &selections, merged).await? else {
        return Ok(None);
    };
    let flattened: Vec<Value> = stale.iter().flat_map(|(_, entries)| entries.iter().cloned()).collect();
    Ok(Some(selection_names(&flattened)))
}

/// `Bouquet::removeStaleSelectionNames()`: the selections that no longer resolve on the
/// bouquet's target are removed, and the names removed returned. `None` when the saved
/// selections aren't lists (left to the editor).
pub async fn remove_stale(mut bouquet: Bouquet, now: Timestamp) -> laravel::Result<Option<Vec<String>>> {
    let Some(mut selections) = selections_of(&bouquet) else {
        return Ok(None);
    };
    let merged = bouquet.merged_playlist_id.is_some_and(|id| id != 0);
    let Some(stale) = stale_selections(&bouquet, &selections, merged).await? else {
        return Ok(None);
    };
    if stale.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let flattened: Vec<Value> = stale.iter().flat_map(|(_, entries)| entries.iter().cloned()).collect();
    let removed = selection_names(&flattened);

    for (key, entries) in &stale {
        let Some(current) = list_at(&selections, key) else {
            return Ok(None);
        };
        let updated: Vec<Value> = if merged {
            let tokens: Vec<(i64, String)> = selection_pairs(entries);
            selection_pairs(&current)
                .into_iter()
                .filter(|pair| !tokens.contains(pair))
                .map(|(playlist_id, name)| json!({ "playlist_id": playlist_id, "name": name }))
                .collect()
        } else {
            current.into_iter().filter(|name| !entries.contains(name)).collect()
        };
        selections.insert((*key).into(), Value::Array(updated));
    }

    let selections = Value::Object(selections);
    if bouquet.group_selections.as_ref() != Some(&selections) {
        bouquet
            .update()
            .group_selections(Some(selections))
            .updated_at(Some(now))
            .await?;
        clear_alias_epg_caches(bouquet.id).await?;
    }
    Ok(Some(removed))
}

/// The selection keys, and the group type (or `category`) each selects.
const KEYS: [(&str, &str); 3] = [
    ("selected_groups", "live"),
    ("selected_vod_groups", "vod"),
    ("selected_categories", "category"),
];

/// `$bouquet->group_selections ?? []` as an object; anything else is left to the editor.
fn selections_of(bouquet: &Bouquet) -> Option<Map<String, Value>> {
    match &bouquet.group_selections {
        None | Some(Value::Null) => Some(Map::new()),
        Some(Value::Array(list)) if list.is_empty() => Some(Map::new()),
        Some(Value::Object(map)) => Some(map.clone()),
        Some(_) => None,
    }
}

/// `$selections[$key] ?? []`: a list, of bare names unless `pairs`; anything else is left to
/// the editor (PHP compares the entries as strings).
fn list_at(selections: &Map<String, Value>, key: &str) -> Option<Vec<Value>> {
    match selections.get(key) {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(list)) => Some(list.clone()),
        Some(_) => None,
    }
}

/// `Bouquet::staleSelectionsByKey()`: per key, the entries that no longer resolve to a
/// selectable group or category on the bouquet's target, in their stored shape.
async fn stale_selections(
    bouquet: &Bouquet,
    selections: &Map<String, Value>,
    merged: bool,
) -> laravel::Result<Option<Vec<(&'static str, Vec<Value>)>>> {
    let mut stale = Vec::new();
    if merged {
        // `collectStaleMergedPairs()`
        for (key, kind) in KEYS {
            let Some(entries) = list_at(selections, key) else {
                return Ok(None);
            };
            let pairs = selection_pairs(&entries);
            if pairs.is_empty() {
                continue;
            }
            let table = if kind == "category" {
                "source_categories"
            } else {
                "source_groups"
            };
            let matches = names_by_playlist(&pairs)
                .into_iter()
                .map(|(playlist_id, names)| col("playlist_id").eq(playlist_id) & col("name").is_in(names));
            let mut query = db::table(table).filter(db::any(matches.collect::<Vec<_>>()));
            if kind != "category" {
                query = query.filter(col("type").eq(kind));
            }
            let resolvable: Vec<(i64, String)> = query.select(["playlist_id", "name"]).get::<(i64, String)>().await?;
            let missing: Vec<Value> = pairs
                .into_iter()
                .filter(|pair| !resolvable.contains(pair))
                .map(|(playlist_id, name)| json!({ "playlist_id": playlist_id, "name": name }))
                .collect();
            if !missing.is_empty() {
                stale.push((key, missing));
            }
        }
        return Ok(Some(stale));
    }

    let playlist_id = bouquet.playlist_id.filter(|id| *id != 0);
    let custom_uuid = match bouquet.custom_playlist_id.filter(|id| *id != 0) {
        Some(id) if playlist_id.is_none() => {
            db::table("custom_playlists")
                .filter(col("id").eq(id))
                .value::<String>("uuid")
                .await?
        }
        _ => None,
    };
    if playlist_id.is_none() && custom_uuid.is_none() {
        return Ok(Some(stale));
    }
    for (key, kind) in KEYS {
        let Some(entries) = list_at(selections, key) else {
            return Ok(None);
        };
        if entries.is_empty() {
            continue;
        }
        let Some(names) = entries
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
        else {
            return Ok(None);
        };
        let resolvable = match (playlist_id, &custom_uuid) {
            (Some(playlist_id), _) => playlist_names(playlist_id, kind, &names).await?,
            (None, Some(uuid)) => custom_names(bouquet.custom_playlist_id.unwrap_or(0), uuid, kind, &names).await?,
            (None, None) => unreachable!(),
        };
        let missing: Vec<Value> = names
            .into_iter()
            .filter(|name| !resolvable.contains(name))
            .map(Value::String)
            .collect();
        if !missing.is_empty() {
            stale.push((key, missing));
        }
    }
    Ok(Some(stale))
}

/// A standard playlist's selectable names among `names`: its provider groups (categories) of
/// the kind, and its own custom groups (categories) that aren't a provider's.
async fn playlist_names(playlist_id: i64, kind: &str, names: &[String]) -> laravel::Result<Vec<String>> {
    let mut resolvable: Vec<String>;
    if kind == "category" {
        resolvable = db::table("source_categories")
            .filter(col("playlist_id").eq(playlist_id) & col("name").is_in(names.to_vec()))
            .pluck("name")
            .await?;
        // `Category::nonProvider()`
        resolvable.extend(
            db::table("categories")
                .filter(
                    col("playlist_id").eq(playlist_id)
                        & !db::exists(db::table("source_categories").filter(
                            col("source_categories.playlist_id").eq(col("categories.playlist_id"))
                                & col("source_categories.name").eq(col("categories.name_internal")),
                        ))
                        & col("name_internal").is_in(names.to_vec()),
                )
                .pluck::<String>("name_internal")
                .await?,
        );
    } else {
        resolvable = db::table("source_groups")
            .filter(col("playlist_id").eq(playlist_id) & col("type").eq(kind) & col("name").is_in(names.to_vec()))
            .pluck("name")
            .await?;
        // `Group::nonProvider()`, soft-deleted groups left out
        resolvable.extend(
            db::table("groups")
                .filter(
                    col("playlist_id").eq(playlist_id)
                        & col("type").eq(kind)
                        & col("custom").eq(true)
                        & !db::exists(db::table("source_groups").filter(
                            col("source_groups.playlist_id").eq(col("groups.playlist_id"))
                                & col("source_groups.type").eq(col("groups.type"))
                                & col("source_groups.name").eq(col("groups.name_internal")),
                        ))
                        & col("name_internal").is_in(names.to_vec())
                        & col("groups.deleted_at").is_null(),
                )
                .pluck::<String>("name_internal")
                .await?,
        );
    }
    Ok(resolvable)
}

/// A custom playlist's selectable names among `names` (`filterableGroupsQuery()`,
/// `filterableCategoriesQuery()`): the playlist's tags on its enabled channels (series), and
/// the provider group (category) of those carrying none of its tags.
async fn custom_names(
    custom_playlist_id: i64,
    uuid: &str,
    kind: &str,
    names: &[String],
) -> laravel::Result<Vec<String>> {
    let (tag_type, morph, members) = if kind == "category" {
        (
            format!("{uuid}-category"),
            SERIES_MORPH,
            db::table("series_custom_playlist")
                .join("series", col("series.id").eq(col("series_custom_playlist.series_id")))
                .filter(
                    col("series_custom_playlist.custom_playlist_id").eq(custom_playlist_id)
                        & col("series.enabled").eq(true),
                )
                .select(["series.id"]),
        )
    } else {
        (
            uuid.to_owned(),
            CHANNEL_MORPH,
            db::table("channel_custom_playlist")
                .join(
                    "channels",
                    col("channels.id").eq(col("channel_custom_playlist.channel_id")),
                )
                .filter(
                    col("channel_custom_playlist.custom_playlist_id").eq(custom_playlist_id)
                        & col("channels.enabled").eq(true)
                        & col("channels.is_vod").eq(kind == "vod"),
                )
                .select(["channels.id"]),
        )
    };

    let tags: Vec<Value> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(
            col("tags.type").eq(tag_type.as_str())
                & col("taggables.taggable_type").eq(morph)
                & col("taggables.taggable_id").is_in(members.clone()),
        )
        .pluck("tags.name")
        .await?;
    // `tags.name->en`: only a string translation is a name
    let mut resolvable: Vec<String> = tags
        .iter()
        .filter_map(|name| name.get("en").and_then(Value::as_str).map(str::to_owned))
        .filter(|name| names.contains(name))
        .collect();

    let (id_column, table) = if kind == "category" {
        ("series.id", "series")
    } else {
        ("channels.id", "channels")
    };
    let untagged = !db::exists(
        db::table("taggables")
            .join("tags", col("tags.id").eq(col("taggables.tag_id")))
            .filter(
                col("taggables.taggable_id").eq(col(id_column))
                    & col("taggables.taggable_type").eq(morph)
                    & col("tags.type").eq(tag_type.as_str()),
            ),
    );
    let fallback: Vec<String> = if kind == "category" {
        db::table("categories")
            .join("series", col("series.category_id").eq(col("categories.id")))
            .filter(col("series.id").is_in(members) & untagged & col("categories.name").is_in(names.to_vec()))
            .pluck("categories.name")
            .await?
    } else {
        db::table(table)
            .filter(col("channels.id").is_in(members) & untagged & col("channels.group").is_in(names.to_vec()))
            .pluck("channels.group")
            .await?
    };
    resolvable.extend(fallback);
    Ok(resolvable)
}
