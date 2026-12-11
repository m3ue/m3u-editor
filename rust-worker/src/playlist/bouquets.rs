//! Adding groups and categories to a bouquet (`AddGroupsToBouquet`), shared by the panel API
//! and the UI.

use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use crate::models::Bouquet;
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
/// `vod` or `category`), once the records are all on the bouquet's playlist.
pub async fn add(
    user_id: i64,
    bouquet_id: i64,
    kind: &str,
    records: Vec<Named>,
    now: Timestamp,
) -> laravel::Result<Added> {
    let bouquet = Bouquet::query()
        .filter(Bouquet::user_id.eq(user_id))
        .find(bouquet_id)
        .await?;
    let Some(mut bouquet) = bouquet.filter(|bouquet| bouquet.playlist_id.is_some()) else {
        return Ok(Added::NotFound);
    };

    let mut playlists: Vec<Option<i64>> = Vec::new();
    for record in &records {
        if !playlists.contains(&record.playlist_id) {
            playlists.push(record.playlist_id);
        }
    }
    if playlists.len() != 1 || playlists[0].unwrap_or(0) != bouquet.playlist_id.unwrap_or(0) {
        return Ok(Added::Mismatch);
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
        Some(_) => return Ok(Added::Malformed),
    };
    let current: Vec<String> = match selections.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => match list
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect::<Option<_>>()
        {
            Some(current) => current,
            None => return Ok(Added::Malformed),
        },
        Some(_) => return Ok(Added::Malformed),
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
        bouquet
            .update()
            .group_selections(Some(selections))
            .updated_at(Some(now))
            .await?;
        clear_alias_epg_caches(bouquet.id).await?;
    }

    Ok(Added::Added {
        added,
        existing: names.len() as i64 - added,
    })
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
