//! The bouquet actions other resources share (`App\Panel\Bouquets\...`).

use laravel::db::{self, col};
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use crate::playlist::groups::groups;
use super::{Call, clear_playlist_epg_cache, hand_back};
use crate::http::response::php_json;
use crate::models::{Bouquet, Category, Group};
use crate::playlist::output::alias::{names_by_playlist, selection_names, selection_pairs};
use crate::playlist::output::channels::{CHANNEL_MORPH, SERIES_MORPH};
use crate::support::strings;

/// `AddGroupsToBouquet`: the bouquet, and the groups or categories whose names join it.
#[laravel::input]
#[validate(anyone)]
struct AddGroups {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    bouquet: i64,
    #[validate(required, one_of("live", "vod", "category"))]
    r#type: String,
}

/// `bouquets/add-groups` (`AddGroupsToBouquet`): merges the records' stable names into the
/// bouquet's selections, once the bouquet is the user's and on the records' one playlist.
pub(super) async fn add_groups(call: &Call<'_>) -> laravel::Result<Response> {
    let input: AddGroups = call.input().await?;
    // (playlist_id, name_internal ?? name) per record, in the order the ids came
    let records: Vec<(i64, Option<i64>, Option<String>)> = if input.r#type == "category" {
        call.owned(
            Category::query(),
            Category::id,
            Category::user_id,
            &input.ids,
            "Category not found.",
        )
        .await?;
        Category::query()
            .find_many(input.ids.iter().copied())
            .await?
            .into_iter()
            .map(|category| {
                (
                    category.id,
                    category.playlist_id,
                    category.name_internal.or(category.name),
                )
            })
            .collect()
    } else {
        call.owned(groups(), Group::id, Group::user_id, &input.ids, "Group not found.")
            .await?;
        groups()
            .filter(Group::id.is_in(input.ids.iter().copied()))
            .get()
            .await?
            .into_iter()
            .map(|group| (group.id, group.playlist_id, group.name_internal.or(group.name)))
            .collect()
    };
    let mut records = records;
    records.sort_by_key(|(id, ..)| input.ids.iter().position(|selected| selected == id));

    let bouquet = Bouquet::query()
        .filter(Bouquet::user_id.eq(call.user.id))
        .find(input.bouquet)
        .await?;
    let Some(mut bouquet) = bouquet.filter(|bouquet| bouquet.playlist_id.is_some()) else {
        return Ok(php_json(200, &json!({ "status": "not_found" })));
    };

    let mut playlists: Vec<Option<i64>> = Vec::new();
    for (_, playlist_id, _) in &records {
        if !playlists.contains(playlist_id) {
            playlists.push(*playlist_id);
        }
    }
    if playlists.len() != 1 || playlists[0].unwrap_or(0) != bouquet.playlist_id.unwrap_or(0) {
        return Ok(php_json(200, &json!({ "status": "mismatch" })));
    }

    let key = match input.r#type.as_str() {
        "vod" => "selected_vod_groups",
        "category" => "selected_categories",
        _ => "selected_groups",
    };

    // `->filter()->unique()`: drops PHP-falsy names, keeps each name's first occurrence
    let mut names: Vec<String> = Vec::new();
    for (.., name) in records {
        if let Some(name) = name.filter(|name| !strings::falsy(name))
            && !names.contains(&name)
        {
            names.push(name);
        }
    }

    // `$bouquet->group_selections ?? []`; anything but an object (or an empty list) is
    // left to the editor
    let mut selections = match &bouquet.group_selections {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Array(list)) if list.is_empty() => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(hand_back()),
    };
    let current: Vec<String> = match selections.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(hand_back)?,
        Some(_) => return Err(hand_back()),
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
    if bouquet.group_selections.as_ref() != Some(&selections) {
        let now = call.fresh_timestamp();
        bouquet
            .update()
            .group_selections(Some(selections))
            .updated_at(Some(now))
            .await?;
        clear_alias_epg_caches(bouquet.id).await?;
    }

    Ok(php_json(
        200,
        &json!({ "status": "added", "added": added, "existing": names.len() as i64 - added }),
    ))
}

/// `CleanUpBouquets`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// The selection keys, and the group type (or `category`) each selects.
const KEYS: [(&str, &str); 3] = [
    ("selected_groups", "live"),
    ("selected_vod_groups", "vod"),
    ("selected_categories", "category"),
];

/// `bouquets/clean-up` (`CleanUpBouquets`): each bouquet's selections that no longer resolve
/// on its target are removed (`Bouquet::removeStaleSelectionNames()`); answers with the names
/// removed (`staleSelectionNames()`, unique across the bouquets).
pub(super) async fn clean_up(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let bouquets = call
        .owned_records(
            Bouquet::query(),
            Bouquet::id,
            Bouquet::user_id,
            &ids,
            "Bouquet not found.",
        )
        .await?;
    let mut removed: Vec<String> = Vec::new();
    for mut bouquet in bouquets {
        let mut selections = selections_of(&bouquet)?;
        let merged = bouquet.merged_playlist_id.is_some_and(|id| id != 0);
        let stale = stale_selections(&bouquet, &selections, merged).await?;
        if stale.is_empty() {
            continue;
        }
        let flattened: Vec<Value> = stale.iter().flat_map(|(_, entries)| entries.iter().cloned()).collect();
        for name in selection_names(&flattened) {
            if !removed.contains(&name) {
                removed.push(name);
            }
        }

        for (key, entries) in &stale {
            let current = list_at(&selections, key)?;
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
            let now = call.fresh_timestamp();
            bouquet
                .update()
                .group_selections(Some(selections))
                .updated_at(Some(now))
                .await?;
            clear_alias_epg_caches(bouquet.id).await?;
        }
    }
    Ok(php_json(200, &json!({ "removed": removed })))
}

/// `$bouquet->group_selections ?? []` as an object; anything else is left to the editor.
fn selections_of(bouquet: &Bouquet) -> laravel::Result<Map<String, Value>> {
    match &bouquet.group_selections {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Array(list)) if list.is_empty() => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err(hand_back()),
    }
}

/// `$selections[$key] ?? []`: a list, of bare names unless `pairs`; anything else is left to
/// the editor (PHP compares the entries as strings).
fn list_at(selections: &Map<String, Value>, key: &str) -> laravel::Result<Vec<Value>> {
    match selections.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(list)) => Ok(list.clone()),
        Some(_) => Err(hand_back()),
    }
}

/// `Bouquet::staleSelectionsByKey()`: per key, the entries that no longer resolve to a
/// selectable group or category on the bouquet's target, in their stored shape.
async fn stale_selections(
    bouquet: &Bouquet,
    selections: &Map<String, Value>,
    merged: bool,
) -> laravel::Result<Vec<(&'static str, Vec<Value>)>> {
    let mut stale = Vec::new();
    if merged {
        // `collectStaleMergedPairs()`
        for (key, kind) in KEYS {
            let pairs = selection_pairs(&list_at(selections, key)?);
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
        return Ok(stale);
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
        return Ok(stale);
    }
    for (key, kind) in KEYS {
        let entries = list_at(selections, key)?;
        if entries.is_empty() {
            continue;
        }
        let names: Vec<String> = entries
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(hand_back)?;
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
    Ok(stale)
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

/// The `Bouquet::updated` hook: attached aliases' cached EPG files were generated against the
/// old selection (`EpgCacheService::clearPlaylistEpgCacheFile()`).
async fn clear_alias_epg_caches(bouquet_id: i64) -> laravel::Result<()> {
    let aliases: Vec<i64> = db::table("bouquet_playlist_alias")
        .filter(col("bouquet_id").eq(bouquet_id))
        .pluck("playlist_alias_id")
        .await?;
    for alias in aliases {
        clear_playlist_epg_cache("playlist_aliases", alias).await?;
    }
    Ok(())
}
