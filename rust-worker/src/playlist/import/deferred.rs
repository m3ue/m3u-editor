//! The edits an import owes the playlist, its bouquets and its aliases once its staging ends
//! (`PlaylistImportDeferred::apply()`): the provider's user info, selections the provider
//! renamed, the renames themselves (`Bouquet::applyProviderRenames()`,
//! `PlaylistAlias::applyProviderGroupRenames()`), and new group names for auto-including
//! bouquets (`Bouquet::appendNewGroupNames()`).

use laravel::db::{self, Values, col};
use serde_json::{Map, Value, json};

use crate::playlist::output::alias::selection_pairs;
use crate::support::app_time;
use crate::support::json as php;
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::strings;

/// `PlaylistAlias::CONTENT_FILTER_KEYS`.
fn filter_key(kind: &str) -> Option<&'static str> {
    match kind {
        "live" => Some("selected_groups"),
        "vod" => Some("selected_vod_groups"),
        "series" => Some("selected_categories"),
        _ => None,
    }
}

#[derive(db::FromRow)]
struct PlaylistRow {
    server_timezone: Option<String>,
    import_prefs: Option<Value>,
}

/// Eloquent's `updated_at` for a save.
async fn now() -> laravel::Result<laravel::time::Timestamp> {
    Ok(app_time::to_second(app_time::now(
        &GeneralSettings::load().await?.timezone(),
    )))
}

/// `PlaylistImportDeferred::apply()`, each playlist write saved as Eloquent would (the
/// `updated` hooks when a column changed).
pub async fn apply(playlist_id: i64, deferred: &Value) -> laravel::Result<()> {
    let row = || async {
        db::table("playlists")
            .filter(col("id").eq(playlist_id))
            .select(["server_timezone", "import_prefs"])
            .first::<PlaylistRow>()
            .await
    };

    // The array cast compares decoded JSON in key order, and jsonb reorders the provider's
    // keys, so Eloquent always finds the user info changed
    if let Some(user_info) = deferred.get("user_info").filter(|info| !info.is_null())
        && let Some(playlist) = row().await?
    {
        let mut values = Values::new().set("xtream_status", user_info.clone());
        if playlist.server_timezone.as_deref().is_none_or(strings::falsy) {
            let timezone = user_info
                .pointer("/server_info/timezone")
                .filter(|value| !value.is_null())
                .map(php::to_string);
            values = values.set("server_timezone", timezone);
        }
        super::editor::save_playlist(playlist_id, values).await?;
    }

    if let Some(Value::Object(prefs)) = deferred.get("import_prefs") {
        for (key, selected) in prefs {
            let Some(playlist) = row().await? else { break };
            let mut import_prefs = match playlist.import_prefs {
                Some(Value::Object(map)) => map,
                _ => Map::new(),
            };
            // Series selections are only rewritten when the playlist stored some
            if key == "selected_categories" && import_prefs.get(key).is_none_or(Value::is_null) {
                continue;
            }
            if import_prefs.get(key) == Some(selected) {
                continue;
            }
            import_prefs.insert(key.clone(), selected.clone());
            super::editor::save_playlist(
                playlist_id,
                Values::new().set("import_prefs", Value::Object(import_prefs)),
            )
            .await?;
        }
    }

    for entry in deferred.get("renames").and_then(Value::as_array).into_iter().flatten() {
        let kind = entry.get(0).map(php::to_string).unwrap_or_default();
        let renames: Vec<(String, String)> = entry
            .get(1)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|pair| Some((php::to_string(pair.get(0)?), php::to_string(pair.get(1)?))))
            .collect();
        apply_bouquet_renames(playlist_id, &kind, &renames).await?;
        apply_alias_renames(playlist_id, &kind, &renames).await?;
    }

    for entry in deferred
        .get("new_group_names")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = entry.get(0).map(php::to_string).unwrap_or_default();
        let names: Vec<String> = entry
            .get(1)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(php::to_string)
            .collect();
        append_new_group_names(playlist_id, &kind, &names).await?;
    }
    Ok(())
}

/// `$renames[$name] ?? $name`, by the last pair naming it (PHP's array keys).
fn renamed<'a>(renames: &'a [(String, String)], name: &'a str) -> &'a str {
    renames
        .iter()
        .rev()
        .find(|(old, _)| old == name)
        .map_or(name, |(_, new)| new.as_str())
}

/// `array_values(array_unique(...))` of strings.
fn unique(names: Vec<String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for name in names {
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    seen
}

/// A bouquet's selections under `key`, as stored.
fn selections(group_selections: &Option<Value>, key: &str) -> Vec<Value> {
    group_selections
        .as_ref()
        .and_then(|selections| selections.get(key))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[derive(db::FromRow)]
struct BouquetRow {
    id: i64,
    group_selections: Option<Value>,
    auto_include_live_patterns: Option<Value>,
    auto_include_vod_patterns: Option<Value>,
}

const BOUQUET_COLUMNS: [&str; 4] = [
    "id",
    "group_selections",
    "auto_include_live_patterns",
    "auto_include_vod_patterns",
];

/// The playlist's standard-target bouquets (`flag` set, when given).
async fn standard_bouquets(playlist_id: i64, flag: Option<&str>) -> laravel::Result<Vec<BouquetRow>> {
    db::table("bouquets")
        .select(BOUQUET_COLUMNS)
        .filter(col("playlist_id").eq(playlist_id))
        .when_some(flag, |query, flag| query.filter(col(flag).eq(true)))
        .order_by(col("id").asc())
        .get()
        .await
}

/// Merged-target bouquets whose merged playlist lists the playlist as a source.
async fn merged_bouquets(playlist_id: i64, flag: Option<&str>) -> laravel::Result<Vec<BouquetRow>> {
    let sources = db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_playlist.merged_playlist_id").eq(col("bouquets.merged_playlist_id")))
        .filter(col("merged_playlist_playlist.playlist_id").eq(playlist_id));
    db::table("bouquets")
        .select(BOUQUET_COLUMNS)
        .filter(col("merged_playlist_id").is_not_null())
        .filter(db::exists(sources))
        .when_some(flag, |query, flag| query.filter(col(flag).eq(true)))
        .order_by(col("id").asc())
        .get()
        .await
}

/// `replaceSelections()`: the key rewritten when it changed, saved as Eloquent would, so the
/// `updated` hook clears the attached aliases' cached EPG files.
async fn replace_selections(
    bouquet: &BouquetRow,
    key: &str,
    current: &[Value],
    updated: Vec<Value>,
) -> laravel::Result<()> {
    if updated.as_slice() == current {
        return Ok(());
    }
    let mut selections = match &bouquet.group_selections {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    selections.insert(key.to_owned(), Value::Array(updated));
    db::table("bouquets")
        .filter(col("id").eq(bouquet.id))
        .update(
            Values::new()
                .set("group_selections", Value::Object(selections))
                .set("updated_at", now().await?),
        )
        .await?;
    let aliases: Vec<i64> = db::table("bouquet_playlist_alias")
        .filter(col("bouquet_id").eq(bouquet.id))
        .pluck("playlist_alias_id")
        .await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[("playlist_aliases", &aliases)]).await
}

fn pairs_json(pairs: Vec<(i64, String)>) -> Vec<Value> {
    pairs
        .into_iter()
        .map(|(playlist_id, name)| json!({"playlist_id": playlist_id, "name": name}))
        .collect()
}

/// `Bouquet::applyProviderRenames()`.
async fn apply_bouquet_renames(playlist_id: i64, kind: &str, renames: &[(String, String)]) -> laravel::Result<()> {
    let Some(key) = filter_key(kind) else {
        return Ok(());
    };
    if renames.is_empty() {
        return Ok(());
    }
    for bouquet in standard_bouquets(playlist_id, None).await? {
        let current = selections(&bouquet.group_selections, key);
        if current.is_empty() {
            continue;
        }
        let updated = unique(
            current
                .iter()
                .map(|name| renamed(renames, &php::to_string(name)).to_owned())
                .collect(),
        );
        replace_selections(
            &bouquet,
            key,
            &current,
            updated.into_iter().map(Value::String).collect(),
        )
        .await?;
    }
    for bouquet in merged_bouquets(playlist_id, None).await? {
        let current = pairs_json(selection_pairs(&selections(&bouquet.group_selections, key)));
        if current.is_empty() {
            continue;
        }
        let updated: Vec<Value> = selection_pairs(&current)
            .into_iter()
            .map(|(id, name)| {
                let name = if id == playlist_id {
                    renamed(renames, &name).to_owned()
                } else {
                    name
                };
                json!({"playlist_id": id, "name": name})
            })
            .collect();
        let updated = pairs_json(selection_pairs(&updated));
        replace_selections(&bouquet, key, &current, updated).await?;
    }
    Ok(())
}

/// `Bouquet::filterAutoIncludeNames()`: every name, or those matching one of the bouquet's
/// patterns for the type. A pattern that doesn't compile matches nothing.
fn auto_include(bouquet: &BouquetRow, kind: &str, names: &[String]) -> Vec<String> {
    let patterns = if kind == "vod" {
        &bouquet.auto_include_vod_patterns
    } else {
        &bouquet.auto_include_live_patterns
    };
    let patterns: Vec<&str> = match patterns {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|pattern| !pattern.is_empty())
            .collect(),
        Some(Value::String(pattern)) if !pattern.is_empty() => vec![pattern.as_str()],
        _ => Vec::new(),
    };
    if patterns.is_empty() {
        return names.to_vec();
    }
    let compiled: Vec<Pattern> = patterns
        .into_iter()
        .filter_map(|pattern| Pattern::from_user_input(pattern, "u").ok())
        .collect();
    names
        .iter()
        .filter(|name| compiled.iter().any(|pattern| pattern.is_match(name)))
        .cloned()
        .collect()
}

/// `Bouquet::appendNewGroupNames()`.
async fn append_new_group_names(playlist_id: i64, kind: &str, names: &[String]) -> laravel::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let (flag, key) = if kind == "vod" {
        ("auto_include_new_vod", "selected_vod_groups")
    } else {
        ("auto_include_new_live", "selected_groups")
    };
    for bouquet in standard_bouquets(playlist_id, Some(flag)).await? {
        let matching = auto_include(&bouquet, kind, names);
        if matching.is_empty() {
            continue;
        }
        let current = selections(&bouquet.group_selections, key);
        let merged = unique(current.iter().map(php::to_string).chain(matching).collect());
        replace_selections(&bouquet, key, &current, merged.into_iter().map(Value::String).collect()).await?;
    }
    for bouquet in merged_bouquets(playlist_id, Some(flag)).await? {
        let matching = auto_include(&bouquet, kind, names);
        if matching.is_empty() {
            continue;
        }
        let current = pairs_json(selection_pairs(&selections(&bouquet.group_selections, key)));
        let added = matching
            .into_iter()
            .map(|name| json!({"playlist_id": playlist_id, "name": name}));
        let updated = pairs_json(selection_pairs(
            &current.iter().cloned().chain(added).collect::<Vec<_>>(),
        ));
        replace_selections(&bouquet, key, &current, updated).await?;
    }
    Ok(())
}

#[derive(db::FromRow)]
struct AliasRow {
    id: i64,
    group_filter: Option<Value>,
}

/// `PlaylistAlias::applyProviderGroupRenames()`: quiet saves (no `updated` hooks).
async fn apply_alias_renames(playlist_id: i64, kind: &str, renames: &[(String, String)]) -> laravel::Result<()> {
    let Some(key) = filter_key(kind) else {
        return Ok(());
    };
    let aliases: Vec<AliasRow> = db::table("playlist_aliases")
        .select(["id", "group_filter"])
        .filter(col("playlist_id").eq(playlist_id))
        .order_by(col("id").asc())
        .get()
        .await?;
    let map = |names: &[Value]| -> Vec<Value> {
        unique(
            names
                .iter()
                .map(|name| renamed(renames, &php::to_string(name)).to_owned())
                .collect(),
        )
        .into_iter()
        .map(Value::String)
        .collect()
    };
    for alias in aliases {
        let mut filter = match alias.group_filter {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        let mut changed = false;
        for field in std::iter::once(key).chain((kind == "live").then_some("live_group_order")) {
            let current = filter.get(field).and_then(Value::as_array).cloned().unwrap_or_default();
            if current.is_empty() {
                continue;
            }
            let updated = map(&current);
            if updated != current {
                filter.insert(field.to_owned(), Value::Array(updated));
                changed = true;
            }
        }
        if changed {
            db::table("playlist_aliases")
                .filter(col("id").eq(alias.id))
                .update(
                    Values::new()
                        .set("group_filter", Value::Object(filter))
                        .set("updated_at", now().await?),
                )
                .await?;
        }
    }
    Ok(())
}
