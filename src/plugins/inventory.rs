//! A bounded live inventory. Saved measurements only, no requests to providers.

use std::collections::HashMap;

use laravel::db::{self, col};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::host::{Answer, Host};
use crate::models::{Channel, ChannelFailover, ChannelScrubber, Playlist, SyncRun};
use crate::support::json::json_encode_ascii;

impl Host {
    pub(super) async fn live_channels(&self, args: &Value) -> Answer {
        let owner = self.user()?;
        let id = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        let after = args["after_id"].as_i64().unwrap_or(0);
        let limit = args["limit"].as_u64().unwrap_or(500).clamp(1, 1000);
        inventory(owner, id, after, limit).await.map_err(|e| e.to_string())
    }
}

async fn inventory(owner: i64, id: i64, after: i64, limit: u64) -> laravel::Result<Value> {
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(id) & Playlist::user_id.eq(owner))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("Playlist not found."))?;
    let syncing = SyncRun::query()
        .filter(SyncRun::playlist_id.eq(id) & SyncRun::status.is_in(vec!["pending", "queued", "running"]))
        .exists()
        .await?;
    let scrubbing = ChannelScrubber::query()
        .filter(ChannelScrubber::playlist_id.eq(id) & ChannelScrubber::user_id.eq(owner))
        .filter(ChannelScrubber::processing.eq(true) | ChannelScrubber::status.eq("processing"))
        .exists()
        .await?;
    let rows = Channel::query()
        .filter(Channel::playlist_id.eq(id) & Channel::user_id.eq(owner))
        .filter(Channel::is_vod.eq(false) & Channel::is_aio_failover_clone.eq(false))
        .filter(Channel::id.gt(after))
        .order_by(Channel::id.asc())
        .limit(limit)
        .get()
        .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let mut links: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut uuids = HashMap::new();
    if !ids.is_empty() {
        uuids = db::table("channels")
            .filter(col("id").is_in(&ids) & col("user_id").eq(owner))
            .select(["id", "uuid"])
            .get::<(i64, Option<String>)>()
            .await?
            .into_iter()
            .collect();
        let backups = db::table("channels")
            .select(["id"])
            .filter(col("user_id").eq(owner) & col("is_vod").eq(false) & col("is_aio_failover_clone").eq(false));
        let failovers = ChannelFailover::query()
            .filter(ChannelFailover::user_id.eq(owner) & ChannelFailover::channel_id.is_in(ids.iter().copied()))
            .filter(col("channel_failover_id").is_in(backups))
            .order_by(ChannelFailover::sort.asc())
            .order_by(ChannelFailover::id.asc())
            .limit(10001)
            .get()
            .await?;
        if failovers.len() > 10000 {
            return Err(laravel::Error::msg("Too many failovers. Request a smaller page."));
        }
        for link in failovers {
            links.entry(link.channel_id).or_default().push(link.channel_failover_id);
        }
    }
    let mut channels = Vec::with_capacity(rows.len());
    for row in rows {
        let identity = json_encode_ascii(&(uuids.get(&row.id), &row.source_id, &row.stream_id));
        let video = row
            .stream_stats
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|stats| {
                stats
                    .iter()
                    .map(|entry| &entry["stream"])
                    .find(|stream| stream["codec_type"] == "video")
            })
            .map(|stream| json!({"width":stream["width"],"height":stream["height"],"codec":stream["codec_name"]}));
        channels.push(json!({
            "id":row.id, "provider_key":hex::encode(Sha256::digest(identity.as_bytes())),
            "name":row.name, "title":row.title, "name_custom":row.name_custom, "title_custom":row.title_custom,
            "channel":row.channel, "sort":row.sort, "stream_id":row.stream_id, "stream_id_custom":row.stream_id_custom,
            "group_id":row.group_id, "group_internal":row.group_internal, "logo_type":row.logo_type,
            "epg_channel_id":row.epg_channel_id, "enabled":row.enabled, "can_merge":row.can_merge,
            "catchup":row.catchup, "last_scrubber_live":row.last_scrubber_live, "last_scrubbed_at":row.last_scrubbed_at,
            "probe_enabled":row.probe_enabled, "stream_stats_probed_at":row.stream_stats_probed_at, "video":video,
            "failover_ids":links.remove(&row.id).unwrap_or_default(),
        }));
    }
    let config = playlist.auto_merge_config.unwrap_or_default();
    Ok(json!({
        "id": id, "status": playlist.status, "synced":playlist.synced, "syncing":syncing, "scrubbing":scrubbing,
        "auto_merge":playlist.auto_merge_channels_enabled, "deactivate_failovers":playlist.auto_merge_deactivate_failover,
        "prefer_catchup_as_primary":config["prefer_catchup_as_primary"], "check_resolution":config["check_resolution"],
        "channels": channels,
    }))
}
