//! Plugins can request specific editor jobs, never an arbitrary job or stream URL.

use laravel::db;
use serde_json::{Value, json};

use super::host::{Answer, Host};
use crate::epg::map_actions;
use crate::jobs::ProbePluginChannels;
use crate::models::{Channel, ChannelScrubber, Epg, EpgMap, Playlist, SyncRun};
use crate::support::{app_time, settings::GeneralSettings};

impl Host {
    pub(super) async fn playlist_maps(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let playlist = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        self.owned_playlist(playlist).await?;
        let maps = EpgMap::query()
            .filter(EpgMap::user_id.eq(user) & EpgMap::playlist_id.eq(playlist))
            .order_by(EpgMap::id.asc())
            .limit(101)
            .get()
            .await
            .map_err(|e| e.to_string())?;
        if maps.len() > 100 {
            return Err("Too many maps for one playlist.".to_owned());
        }
        Ok(maps
            .into_iter()
            .map(|map| {
                json!({"id":map.id,"epg_id":map.epg_id,"name":map.name,
            "status":map.status,"processing":map.processing,"mapped_at":map.mapped_at,"mapped_count":map.mapped_count})
            })
            .collect())
    }

    pub(super) async fn run_map(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let id = args["map_id"].as_i64().ok_or("Expected a map ID.")?;
        db::transaction(async |_| {
            let map = EpgMap::query()
                .filter(EpgMap::id.eq(id) & EpgMap::user_id.eq(user))
                .lock_for_update()
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg("Map not found."))?;
            let playlist = map
                .playlist_id
                .ok_or_else(|| laravel::Error::msg("Expected a playlist map."))?;
            idle_playlist(user, playlist).await?;
            if !Epg::query()
                .filter(Epg::id.eq(map.epg_id) & Epg::user_id.eq(user) & Epg::processing.eq(false))
                .exists()
                .await?
            {
                return Err(laravel::Error::msg("Guide unavailable."));
            }
            let busy = map.processing || matches!(map.status.as_str(), "processing" | "pending");
            if self.dry_run || busy {
                return Ok(json!({"queued":false, "busy":busy, "dry_run":self.dry_run}));
            }
            let now = app_time::now(&GeneralSettings::load().await?.timezone());
            let queued = map_actions::run(&map, false, now).await?;
            Ok(json!({"queued":queued,"busy":false,"dry_run":false}))
        })
        .await
        .map_err(|e| e.to_string())
    }

    pub(super) async fn probe_live(&self, args: &Value) -> Answer {
        let user_id = self.user()?;
        let playlist_id = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        let ids: Vec<i64> = serde_json::from_value(args["ids"].clone()).map_err(|_| "Expected channel IDs.")?;
        check_probe(user_id, playlist_id, &ids)
            .await
            .map_err(|e| e.to_string())?;
        if !self.dry_run {
            ProbePluginChannels {
                playlist_id,
                user_id,
                ids,
            }
            .dispatch()
            .await
            .map_err(|e| e.to_string())?;
        }
        Ok(json!({"requested":!self.dry_run,"dry_run":self.dry_run}))
    }
}

async fn idle_playlist(user: i64, id: i64) -> laravel::Result<()> {
    if !Playlist::query()
        .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user) & Playlist::status.ne("processing"))
        .exists()
        .await?
        || SyncRun::query()
            .filter(SyncRun::playlist_id.eq(id) & SyncRun::status.is_in(vec!["pending", "queued", "running"]))
            .exists()
            .await?
        || ChannelScrubber::query()
            .filter(ChannelScrubber::playlist_id.eq(id))
            .filter(ChannelScrubber::processing.eq(true) | ChannelScrubber::status.eq("processing"))
            .exists()
            .await?
    {
        return Err(laravel::Error::msg("Playlist unavailable or busy."));
    }
    Ok(())
}

pub(crate) async fn check_probe(user: i64, playlist: i64, ids: &[i64]) -> laravel::Result<()> {
    idle_playlist(user, playlist).await?;
    if !(1..=30).contains(&ids.len())
        || Channel::query()
            .filter(
                Channel::id.is_in(ids.iter().copied()) & Channel::playlist_id.eq(playlist) & Channel::user_id.eq(user),
            )
            .filter(Channel::is_vod.eq(false) & Channel::probe_enabled.eq(true))
            .filter(Channel::is_aio_failover_clone.eq(false) & Channel::aio_integration_id.is_null())
            .count()
            .await? as usize
            != ids.len()
    {
        return Err(laravel::Error::msg(
            "Expected 1 to 30 distinct probe-enabled live channels on this playlist.",
        ));
    }
    Ok(())
}
