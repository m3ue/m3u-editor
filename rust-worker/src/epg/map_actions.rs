//! An EPG map's actions (`App\Panel\EpgMaps\RunEpgMaps`, the EPG Maps page's Map EPG to
//! Playlist and `UnmapPlaylistEpg`), on records the caller has already authorized. `now` is the
//! request's `freshTimestamp()`, as a `timestamp(0)` column stores it.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;

use crate::jobs::StartEpgMap;
use crate::models::{Channel, EpgMap};
use crate::playlist::sync_reset;

/// `RunEpgMaps` for one map: a run skips a map already pending or processing (false); a restart
/// stops the run in flight first and clears its `processing` claim, so a run that died without
/// finishing can start again.
pub async fn run(map: &EpgMap, restart: bool, now: Timestamp) -> laravel::Result<bool> {
    if !restart && matches!(map.status.as_str(), "processing" | "pending") {
        return Ok(false);
    }
    if restart {
        // The old run's queued jobs are skipped, so they don't keep mapping beside this one
        sync_reset::record_reset("EpgMap", map.id).await?;
    }
    let mut values = Values::new();
    let mut dirty = false;
    if map.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    if map.progress != 0.0 {
        values = values.set("progress", 0.0);
        dirty = true;
    }
    if map.processing {
        values = values.set("processing", false);
        dirty = true;
    }
    if dirty {
        EpgMap::query()
            .filter(EpgMap::id.eq(map.id))
            .update_values(values.set("updated_at", now))
            .await?;
    }
    StartEpgMap {
        epg_id: map.epg_id,
        playlist_id: map.playlist_id,
        epg_map_id: map.id,
        // `microtime(true)`, after the restart's reset, for the run's reset guard
        queued_at: Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    Ok(true)
}

/// A new map for Map EPG to Playlist (`MapPlaylistChannelsToEpg` without a map), which
/// `StartEpgMap` then claims, names and runs as it does any other.
pub struct NewMap {
    pub user_id: i64,
    pub epg_id: i64,
    /// None for a map of hand-picked channels.
    pub playlist_id: Option<i64>,
    /// The hand-picked channels (`channels`), mapped instead of a playlist's.
    pub channels: Option<Vec<i64>>,
    pub group_ids: Option<Vec<i64>>,
    pub r#override: bool,
    pub recurring: bool,
    pub settings: serde_json::Value,
}

pub async fn map(new: NewMap, name: &str, uuid: &str, now: Timestamp) -> laravel::Result<i64> {
    let id = db::table("epg_maps")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", uuid)
                .set("epg_id", new.epg_id)
                .set("playlist_id", new.playlist_id)
                .set("user_id", new.user_id)
                .set("status", "processing")
                .set("processing", false)
                .set("override", new.r#override)
                .set("recurring", new.recurring)
                .set("settings", new.settings)
                .set("channels", new.channels.map(|ids| serde_json::json!(ids)))
                .set("group_ids", new.group_ids.map(|ids| serde_json::json!(ids)))
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    StartEpgMap {
        epg_id: new.epg_id,
        playlist_id: new.playlist_id,
        epg_map_id: id,
        queued_at: Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    Ok(id)
}

/// `UnmapPlaylistEpg` for one playlist: every live channel loses its EPG channel, and the
/// playlist's cached EPG file is removed.
pub async fn unmap_playlist(playlist_id: i64, now: Timestamp) -> laravel::Result<u64> {
    // `$playlist->live_channels()`
    let unmapped = Channel::query()
        .filter(
            Channel::is_aio_failover_clone.eq(false) & Channel::playlist_id.eq(playlist_id) & Channel::is_vod.eq(false),
        )
        .update_values(Values::new().set("epg_channel_id", None::<i64>).set("updated_at", now))
        .await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[("playlists", &[playlist_id])]).await?;
    Ok(unmapped)
}

/// `EpgMap->delete()`: its review candidates cascade.
pub async fn delete(map: &EpgMap) -> laravel::Result<()> {
    db::table("epg_maps").filter(col("id").eq(map.id)).delete().await?;
    Ok(())
}
