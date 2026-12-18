//! `TagRenamePropagationService`: a custom playlist's group or category tag renamed carries its
//! new name into the bouquets and alias group filters that list it by name, which would
//! otherwise stop matching (#1391), as the provider rename pass does for a source's groups.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use serde_json::{Map, Value};

#[derive(db::FromRow)]
struct Row {
    id: i64,
    lists: Option<Value>,
}

/// The tag of `tag_type` (a custom playlist's UUID, with `-category` for a series category)
/// renamed from `old` to `new`, in its playlist's bouquets and aliases. Group tags are shared by
/// live and VOD, and only they have the aliases' live group order.
pub async fn propagate(tag_type: &str, old: &str, new: &str, now: Timestamp) -> laravel::Result<()> {
    if old.is_empty() || new.is_empty() || old == new {
        return Ok(());
    }
    let (uuid, category) = match tag_type.strip_suffix("-category") {
        Some(uuid) => (uuid, true),
        None => (tag_type, false),
    };
    let Some(custom_playlist_id) = db::table("custom_playlists")
        .filter(col("uuid").eq(uuid))
        .value::<i64>("id")
        .await?
    else {
        return Ok(());
    };
    let keys: &[&str] = if category {
        &["selected_categories"]
    } else {
        &["selected_groups", "selected_vod_groups"]
    };

    let bouquets: Vec<Row> = db::table("bouquets")
        .select([col("id").alias("id"), col("group_selections").alias("lists")])
        .filter(col("custom_playlist_id").eq(custom_playlist_id))
        .order_by(col("id").asc())
        .get()
        .await?;
    for bouquet in bouquets {
        if let Some(lists) = rewritten(bouquet.lists, keys, old, new) {
            db::table("bouquets")
                .filter(col("id").eq(bouquet.id))
                .update(Values::new().set("group_selections", lists).set("updated_at", now))
                .await?;
            // `Bouquet::updated`: the attached aliases' guides were built on the old selection
            crate::playlist::bouquets::clear_alias_epg_caches(bouquet.id).await?;
        }
    }

    let alias_keys: Vec<&str> = keys
        .iter()
        .copied()
        .chain((!category).then_some("live_group_order"))
        .collect();
    let aliases: Vec<Row> = db::table("playlist_aliases")
        .select([col("id").alias("id"), col("group_filter").alias("lists")])
        .filter(col("custom_playlist_id").eq(custom_playlist_id))
        .order_by(col("id").asc())
        .get()
        .await?;
    for alias in aliases {
        if let Some(filter) = rewritten(alias.lists, &alias_keys, old, new) {
            db::table("playlist_aliases")
                .filter(col("id").eq(alias.id))
                .update(Values::new().set("group_filter", filter).set("updated_at", now))
                .await?;
            crate::playlist::output::epg::bulk_delete_cache_files(&[("playlist_aliases", &[alias.id])]).await?;
        }
    }
    Ok(())
}

/// The lists under `keys` with `old` renamed to `new` (each name once, in order), or None when
/// none of them listed it.
fn rewritten(lists: Option<Value>, keys: &[&str], old: &str, new: &str) -> Option<Value> {
    let mut lists = match lists {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let mut changed = false;
    for key in keys {
        let Some(current) = lists.get(*key).and_then(Value::as_array) else {
            continue;
        };
        if !current.iter().any(|name| name.as_str() == Some(old)) {
            continue;
        }
        let mut renamed: Vec<Value> = Vec::new();
        for name in current {
            let name = if name.as_str() == Some(old) {
                Value::String(new.to_owned())
            } else {
                name.clone()
            };
            if !renamed.contains(&name) {
                renamed.push(name);
            }
        }
        lists.insert((*key).to_owned(), Value::Array(renamed));
        changed = true;
    }
    changed.then_some(Value::Object(lists))
}
