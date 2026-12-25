//! Plugins can request specific editor jobs, never an arbitrary job or stream URL. Each request
//! answers whether the job was queued, or why not (`busy`, `dry_run`); the job runs later.

use laravel::db;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use super::host::{Answer, Host};
use super::inventory::Activity;
use crate::epg::map_actions;
use crate::jobs::ProbePluginChannels;
use crate::models::{Channel, ChannelScrubber, Epg, EpgMap, ExtensionPluginRun, Playlist};
use crate::playlist::channel_scrubber;
use crate::support::{app_time, settings::GeneralSettings};

/// The most channels one probe takes.
const MAX_PROBED: usize = 30;

impl Host {
    pub(super) async fn playlist_maps(&self, args: &Value) -> Answer {
        let playlist = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        self.owned_playlist(playlist).await?;
        let maps = EpgMap::query()
            .filter(EpgMap::user_id.eq(self.user()?) & EpgMap::playlist_id.eq(playlist))
            .order_by(EpgMap::id.asc())
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(maps
            .into_iter()
            .map(|map| {
                json!({
                    "id": map.id,
                    "epg_id": map.epg_id,
                    "name": map.name,
                    "status": map.status,
                    "processing": map.processing,
                    "mapped_at": map.mapped_at,
                    "mapped_count": map.mapped_count,
                })
            })
            .collect())
    }

    pub(super) async fn playlist_scrubbers(&self, args: &Value) -> Answer {
        let playlist = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        self.owned_playlist(playlist).await?;
        let scrubbers = ChannelScrubber::query()
            .filter(ChannelScrubber::user_id.eq(self.user()?) & ChannelScrubber::playlist_id.eq(playlist))
            .order_by(ChannelScrubber::id.asc())
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(scrubbers
            .into_iter()
            .map(|scrubber| {
                json!({
                    "id": scrubber.id,
                    "name": scrubber.name,
                    "status": scrubber.status,
                    "processing": scrubber.processing,
                    "include_vod": scrubber.include_vod,
                    "disable_dead": scrubber.disable_dead,
                    "enable_live": scrubber.enable_live,
                    "last_run_at": scrubber.last_run_at,
                    "channel_count": scrubber.channel_count,
                    "dead_count": scrubber.dead_count,
                })
            })
            .collect())
    }

    pub(super) async fn run_map(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let id = args["map_id"].as_i64().ok_or("Expected a map ID.")?;
        self.refuse_own_echo(id).await?;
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
            let guide = Epg::query()
                .filter(Epg::id.eq(map.epg_id) & Epg::user_id.eq(user))
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg("Guide not found."))?;
            let busy = map.processing
                || matches!(map.status.as_str(), "processing" | "pending")
                || guide.processing
                || busy_playlist(user, playlist).await?;
            if self.dry_run || busy {
                return Ok(self.requested(false, busy));
            }
            let queued = map_actions::run(&map, false, now().await?).await?;
            Ok(self.requested(queued, !queued))
        })
        .await
        .map_err(|error: laravel::Error| error.to_string())
    }

    pub(super) async fn run_scrubber(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let id = args["scrubber_id"].as_i64().ok_or("Expected a scrubber ID.")?;
        db::transaction(async |_| {
            let scrubber = ChannelScrubber::query()
                .filter(ChannelScrubber::id.eq(id) & ChannelScrubber::user_id.eq(user))
                .lock_for_update()
                .first()
                .await?
                .ok_or_else(|| laravel::Error::msg("Channel scrubber not found."))?;
            let playlist = scrubber
                .playlist_id
                .ok_or_else(|| laravel::Error::msg("The channel scrubber has no playlist."))?;
            let busy = scrubber.processing || busy_playlist(user, playlist).await?;
            if self.dry_run || busy {
                return Ok(self.requested(false, busy));
            }
            // A scrubber that never ran is `pending`, which isn't a run in progress
            let queued = channel_scrubber::queue_run(&scrubber, scrubber.status == "pending", now().await?).await?;
            Ok(self.requested(queued, !queued))
        })
        .await
        .map_err(|error: laravel::Error| error.to_string())
    }

    pub(super) async fn probe_live(&self, args: &Value) -> Answer {
        let user_id = self.user()?;
        let playlist_id = args["playlist_id"].as_i64().ok_or("Expected a playlist ID.")?;
        let ids: Vec<i64> = serde_json::from_value(args["ids"].clone()).map_err(|_| "Expected channel IDs.")?;
        let check = async {
            check_probe(user_id, playlist_id, &ids).await?;
            busy_playlist(user_id, playlist_id).await
        };
        let busy = check.await.map_err(|error: laravel::Error| error.to_string())?;
        if self.dry_run || busy {
            return Ok(self.requested(false, busy));
        }
        // No job when the playlist's last probe is still queued or running (`unique_for`)
        let queued = ProbePluginChannels {
            playlist_id,
            user_id,
            ids,
        }
        .dispatch()
        .await
        .map_err(|error| error.to_string())?
        .is_some();
        Ok(self.requested(queued, !queued))
    }

    fn requested(&self, queued: bool, busy: bool) -> Value {
        json!({"queued": queued, "busy": busy, "dry_run": self.dry_run})
    }

    /// Refuses to run the map whose end fired this `after.epg.map` run, which would never stop.
    async fn refuse_own_echo(&self, map_id: i64) -> Result<(), String> {
        let run = ExtensionPluginRun::query()
            .filter(ExtensionPluginRun::id.eq(self.run_id))
            .first()
            .await
            .map_err(|error| error.to_string())?;
        let echo = run.is_some_and(|run| {
            run.hook.as_deref() == Some("after.epg.map")
                && run
                    .payload
                    .is_some_and(|payload| payload["map_id"].as_i64() == Some(map_id))
        });
        if echo {
            return Err("A map can't be run again from its own after.epg.map hook.".to_owned());
        }
        Ok(())
    }
}

async fn now() -> laravel::Result<Timestamp> {
    Ok(app_time::now(&GeneralSettings::load().await?.timezone()))
}

pub(crate) async fn busy_playlist(user: i64, id: i64) -> laravel::Result<bool> {
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(id) & Playlist::user_id.eq(user))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("Playlist not found."))?;
    Ok(Activity::of(&playlist).await?.busy())
}

pub(crate) async fn check_probe(user: i64, playlist: i64, ids: &[i64]) -> laravel::Result<()> {
    let eligible = Channel::query()
        .filter(Channel::id.is_in(ids.iter().copied()) & Channel::playlist_id.eq(playlist) & Channel::user_id.eq(user))
        .filter(Channel::is_vod.eq(false) & Channel::probe_enabled.eq(true))
        .filter(Channel::is_aio_failover_clone.eq(false) & Channel::aio_integration_id.is_null());
    if !(1..=MAX_PROBED).contains(&ids.len()) || eligible.count().await? as usize != ids.len() {
        return Err(laravel::Error::msg(
            "Expected 1 to 30 distinct probe-enabled live channels on this playlist.",
        ));
    }
    Ok(())
}
