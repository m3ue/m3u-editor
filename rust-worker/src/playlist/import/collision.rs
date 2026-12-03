//! `ProcessM3uImport::assignCollisionSourceIds()`, `existingCollisionRows()` and their
//! helpers: the M3U `source_id` of each channel (an md5 of title, name and group), kept
//! stable for duplicate-named entries across syncs.

use std::collections::HashMap;

use laravel::db::{self, Builder, col};
use laravel::stream::TryStreamExt;
use md5::{Digest, Md5};

use super::ChannelRow;
use crate::support::json::Key;

pub fn md5_hex(value: &str) -> String {
    let digest = Md5::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A channel the group's entries may already own.
#[derive(Debug, Clone)]
pub struct ExistingRow {
    pub source_key: String,
    pub source_id: String,
    pub stream_id: Option<String>,
    pub url: Option<String>,
    pub is_vod: bool,
}

/// `existingCollisionRows()`: every imported channel in the group, plus channels of a
/// duplicate name moved to another group (found by the ids that name can hash to).
pub async fn existing_rows(
    playlist_id: i64,
    group_id: i64,
    group_name: &str,
    channels: &[ChannelRow],
) -> laravel::Result<Vec<ExistingRow>> {
    let mut counts: Vec<(Key, String, usize)> = Vec::new();
    let mut count_index: HashMap<Key, usize> = HashMap::new();
    for key in channels.iter().filter_map(|channel| channel.source_key.as_deref()) {
        if key.is_empty() {
            continue;
        }
        let php_key = Key::from_php_string(key);
        match count_index.get(&php_key) {
            Some(&at) => counts[at].2 += 1,
            None => {
                count_index.insert(php_key.clone(), counts.len());
                counts.push((php_key, key.to_string(), 1));
            }
        }
    }
    let count_of = |key: &str| {
        count_index
            .get(&Key::from_php_string(key))
            .map_or(0, |&at| counts[at].2)
    };

    let mut candidates: Vec<String> = Vec::new();
    let mut seen_candidates: HashMap<String, ()> = HashMap::new();
    let mut add = |id: String| {
        if seen_candidates.insert(id.clone(), ()).is_none() {
            candidates.push(id);
        }
    };
    for (_, key, count) in &counts {
        if *count < 2 {
            continue;
        }
        add(md5_hex(key));
        for n in 1..=count + 5 {
            add(md5_hex(&format!("{key}:dup:{n}")));
        }
    }
    for channel in channels {
        let key = channel.source_key.as_deref().unwrap_or("");
        let tvg_id = channel.stream_id.as_deref().unwrap_or("");
        if tvg_id.is_empty() || count_of(key) < 2 {
            continue;
        }
        add(md5_hex(&format!("{key}|sid:{tvg_id}")));
        add(md5_hex(&format!("{key}|sid:{tvg_id}:dup:1")));
    }

    // Keyed by source_id and type; a later row with the same key keeps the earlier position
    let mut rows: Vec<ExistingRow> = Vec::new();
    let mut positions: HashMap<(String, bool), usize> = HashMap::new();
    let mut collect = |row: CollisionRow| {
        let source_id = row.source_id;
        let is_vod = row.is_vod.unwrap_or(false);
        let existing = ExistingRow {
            source_key: format!(
                "{}{}{group_name}",
                row.title.unwrap_or_default(),
                row.name.unwrap_or_default()
            ),
            source_id: source_id.clone(),
            stream_id: row.stream_id,
            url: row.url,
            is_vod,
        };
        match positions.get(&(source_id.clone(), is_vod)) {
            Some(&at) => rows[at] = existing,
            None => {
                positions.insert((source_id, is_vod), rows.len());
                rows.push(existing);
            }
        }
    };

    // `DB::table('channels')->where(...)->select([...])`
    let query = || -> Builder {
        db::table("channels")
            .filter(col("playlist_id").eq(playlist_id) & col("is_custom").eq(false) & col("source_id").is_not_null())
            .select(["source_id", "title", "name", "stream_id", "url", "is_vod"])
    };
    let mut in_group = query().filter(col("group_id").eq(group_id)).cursor::<CollisionRow>();
    while let Some(row) = in_group.try_next().await? {
        collect(row);
    }
    for ids in candidates.chunks(1000) {
        for row in query()
            .filter(col("source_id").is_in(ids.iter().cloned()))
            .get::<CollisionRow>()
            .await?
        {
            collect(row);
        }
    }

    Ok(rows)
}

#[derive(db::FromRow)]
struct CollisionRow {
    source_id: String,
    title: Option<String>,
    name: Option<String>,
    stream_id: Option<String>,
    url: Option<String>,
    is_vod: Option<bool>,
}

/// `assignCollisionSourceIds()`: sets each channel's `source_id` from its `source_key`.
pub fn assign(channels: &mut [ChannelRow], existing: &[ExistingRow]) {
    let mut families: Vec<(String, Vec<usize>)> = Vec::new();
    let mut family_index: HashMap<Key, usize> = HashMap::new();
    for (index, channel) in channels.iter().enumerate() {
        let key = channel.source_key.clone().unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        let php_key = Key::from_php_string(&key);
        match family_index.get(&php_key) {
            Some(&at) => families[at].1.push(index),
            None => {
                family_index.insert(php_key, families.len());
                families.push((key, vec![index]));
            }
        }
    }

    let mut rows_by_family: HashMap<usize, Vec<&ExistingRow>> = HashMap::new();
    for row in existing {
        if let Some(&at) = family_index.get(&Key::from_php_string(&row.source_key)) {
            rows_by_family.entry(at).or_default().push(row);
        }
    }

    for (at, (key, indexes)) in families.iter().enumerate() {
        let entries: Vec<&ChannelRow> = indexes.iter().map(|&index| &channels[index]).collect();
        let mut source_ids = fresh_ids(key, &entries);

        let rows = rows_by_family.remove(&at).unwrap_or_default();
        let already_owned = entries.len() == 1 && rows.len() == 1 && rows[0].source_id == source_ids[0];
        if !rows.is_empty() && !already_owned {
            source_ids = match_existing(key, &entries, &source_ids, rows);
        }

        for (position, &index) in indexes.iter().enumerate() {
            channels[index].source_id = Some(source_ids[position].clone());
        }
    }

    for channel in channels.iter_mut() {
        channel.source_key = None;
    }
}

/// `freshCollisionSourceIds()`
fn fresh_ids(key: &str, entries: &[&ChannelRow]) -> Vec<String> {
    if entries.len() == 1 {
        return vec![md5_hex(key)];
    }

    let mut ids = Vec::with_capacity(entries.len());
    let mut ordinal = 0;
    let mut stable_seen: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let tvg_id = entry.stream_id.as_deref().unwrap_or("");
        if tvg_id.is_empty() {
            ids.push(if ordinal == 0 {
                md5_hex(key)
            } else {
                md5_hex(&format!("{key}:dup:{ordinal}"))
            });
            ordinal += 1;
        } else {
            let composite = format!("{key}|sid:{tvg_id}");
            let count = stable_seen.entry(composite.clone()).or_insert(0);
            ids.push(if *count == 0 {
                md5_hex(&composite)
            } else {
                md5_hex(&format!("{composite}:dup:{count}"))
            });
            *count += 1;
        }
    }
    ids
}

/// One matching rule of `matchExistingSourceIds()`: entry, row, entry position.
type Pass<'a> = dyn Fn(&ChannelRow, &ExistingRow, usize) -> bool + 'a;

/// `matchExistingSourceIds()`
fn match_existing(key: &str, entries: &[&ChannelRow], fresh: &[String], rows: Vec<&ExistingRow>) -> Vec<String> {
    let entry_tvg = |entry: &ChannelRow| entry.stream_id.clone().unwrap_or_default();
    let entry_url = |entry: &ChannelRow| entry.url.clone().unwrap_or_default();
    let row_tvg = |row: &ExistingRow| row.stream_id.clone().unwrap_or_default();
    let row_url = |row: &ExistingRow| row.url.clone().unwrap_or_default();

    let passes: [&Pass<'_>; 5] = [
        &|entry, row, _| {
            !entry_tvg(entry).is_empty() && entry_tvg(entry) == row_tvg(row) && entry_url(entry) == row_url(row)
        },
        &|entry, row, _| !entry_tvg(entry).is_empty() && entry_tvg(entry) == row_tvg(row),
        &|entry, row, _| !entry_url(entry).is_empty() && entry_url(entry) == row_url(row),
        &|_, row, position| row.source_id == fresh[position],
        &|entry, row, _| entry_tvg(entry).is_empty() || row_tvg(row).is_empty() || entry_tvg(entry) == row_tvg(row),
    ];

    let mut remaining: Vec<Option<&ExistingRow>> = rows.into_iter().map(Some).collect();
    let mut ids: Vec<Option<String>> = vec![None; entries.len()];
    for matches in passes {
        for (position, entry) in entries.iter().enumerate() {
            if ids[position].is_some() {
                continue;
            }
            for slot in remaining.iter_mut() {
                if let Some(row) = *slot
                    && entry.is_vod() == row.is_vod
                    && matches(entry, row, position)
                {
                    ids[position] = Some(row.source_id.clone());
                    *slot = None;
                    break;
                }
            }
        }
    }

    // Unmatched rows belong to dropped entries; new entries must not take them over
    let typed = |id: &str, is_vod: bool| format!("{id}|{}", i32::from(is_vod));
    let mut taken: HashMap<String, ()> = HashMap::new();
    for (position, entry) in entries.iter().enumerate() {
        if let Some(id) = &ids[position] {
            taken.insert(typed(id, entry.is_vod()), ());
        }
    }
    for row in remaining.into_iter().flatten() {
        taken.insert(typed(&row.source_id, row.is_vod), ());
    }

    for (position, entry) in entries.iter().enumerate() {
        if ids[position].is_some() {
            continue;
        }
        let mut id = fresh[position].clone();
        let mut n = 1;
        while taken.contains_key(&typed(&id, entry.is_vod())) {
            id = md5_hex(&format!("{key}:dup:{n}"));
            n += 1;
        }
        taken.insert(typed(&id, entry.is_vod()), ());
        ids[position] = Some(id);
    }

    ids.into_iter().map(Option::unwrap_or_default).collect()
}
