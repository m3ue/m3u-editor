use laravel::db::{self, Values, col};
use laravel::queue::{Queueable, job};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::epg::mapping::{self, CandidateOptions, MapContext, Options};
use crate::models::{Epg, EpgMap, Playlist};
use crate::notifications::Notification;
use crate::playlist::sync_reset;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, strings};

/// Queued by the editor's `MapPlaylistChannelsToEpg` in place of its chunk, gather and update
/// jobs, then completes the map (`MapEpgToChannelsComplete`); a run the map's restart stopped
/// reports nothing, as the guarded chain's skipped jobs don't.
#[derive(Queueable)]
pub struct MapEpgChannels {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.map-channels", tries = 1, timeout = 120.minutes())]
impl MapEpgChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match mapping::map(&self.options, &timezone).await {
            Ok(counts) if counts.reset => {
                tracing::info!(
                    map_id = self.options.map_id,
                    "EPG mapping stopped: the map was restarted"
                );
                Ok(())
            }
            Ok(counts) => {
                tracing::info!(
                    map_id = self.options.map_id,
                    mapped = counts.mapped,
                    "mapped EPG channels"
                );
                match MapContext::deserialize(&self.context) {
                    Ok(context) => mapping::complete(&context, counts.mapped, &timezone).await,
                    Err(error) => Err(laravel::Error::msg(format!("EPG mapping without its context: {error}"))),
                }
            }
            Err(error) => fail(&self.context, &error.to_string(), &timezone).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        fail(
            &self.context,
            &error.to_string(),
            &app_time::timezone(self.timezone.as_deref()),
        )
        .await
    }
}

async fn fail(context: &Value, message: &str, timezone: &laravel::time::tz::TimeZone) -> laravel::Result<()> {
    match MapContext::deserialize(context) {
        Ok(context) => mapping::fail(&context, message, timezone).await,
        Err(_) => Ok(()),
    }
}

/// `BuildEpgMapCandidatesJob`, queued by the panel's build: builds the candidates, then marks
/// the review ready and notifies. A build skips itself once the review is reset or built again
/// after it was queued, so a cleared list stays clear and only the newest build notifies.
#[derive(Queueable)]
pub struct BuildEpgMapCandidates {
    pub options: CandidateOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    /// When the build was queued (`microtime(true)`), for `map_review::CANDIDATES_RESET`.
    #[serde(default)]
    pub queued_at: Option<f64>,
}

#[job(name = "epg.build-map-candidates", tries = 1, timeout = 10.minutes())]
impl BuildEpgMapCandidates {
    async fn handle(self) -> laravel::Result<()> {
        if self.superseded().await? {
            return Ok(());
        }
        let timezone = app_time::timezone(self.timezone.as_deref());
        match mapping::build_candidates(&self.options, &timezone).await {
            Ok(reviewed) => {
                tracing::info!(map_id = self.options.map_id, reviewed, "built EPG map candidates");
                // Reset or built again while this one ran: the newer request owns the review
                if self.superseded().await? {
                    return Ok(());
                }
                mapping::candidates_built(self.options.map_id, &timezone).await
            }
            Err(error) => {
                tracing::error!(
                    "Rust worker EPG map candidate build failed for map {}: {error}",
                    self.options.map_id
                );
                // The UI stops waiting
                EpgMap::query()
                    .filter(EpgMap::id.eq(self.options.map_id))
                    .update_values(Values::new().set("candidates_building", false))
                    .await?;
                Ok(())
            }
        }
    }
}

impl BuildEpgMapCandidates {
    /// Whether the map's review was reset or built again after this build was queued.
    async fn superseded(&self) -> laravel::Result<bool> {
        match self.queued_at {
            Some(queued_at) => {
                sync_reset::was_reset(crate::epg::map_review::CANDIDATES_RESET, self.options.map_id, queued_at).await
            }
            None => Ok(false),
        }
    }
}

/// The editor's `MapPlaylistChannelsToEpg` for a map the panel runs (it always names the map):
/// skipped once the map is restarted after it was queued, then the map claimed (a run already
/// in progress keeps it), its channels counted and the mapping (`MapEpgChannels`) queued.
#[derive(Queueable)]
pub struct StartEpgMap {
    pub epg_id: i64,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    pub epg_map_id: i64,
    /// When the run was queued (`microtime(true)`), for the map's reset guard.
    pub queued_at: f64,
}

#[job(name = "epg.start-map", tries = 1, timeout = 10.minutes())]
impl StartEpgMap {
    async fn handle(self) -> laravel::Result<()> {
        // `SkipIfSyncReset`
        if sync_reset::was_reset("EpgMap", self.epg_map_id, self.queued_at).await? {
            return Ok(());
        }
        let start = app_time::instant();
        let batch_no = strings::ordered_uuid(start);
        let timezone = app_time::timezone(Some(&GeneralSettings::load().await?.timezone_name()));

        let Some(epg) = Epg::find(self.epg_id).await? else {
            tracing::error!(
                "Error processing EPG mapping: Unable to map to the selected EPG, it no longer exists. Please select a different EPG and try again."
            );
            return Ok(());
        };
        let playlist = match self.playlist_id {
            Some(id) => Playlist::query().filter(Playlist::id.eq(id)).first().await?,
            None => None,
        };
        let Some(map) = EpgMap::find(self.epg_map_id).await? else {
            tracing::error!("EPG Map not found for ID: {}", self.epg_map_id);
            return Ok(());
        };

        // Claimed only while no run holds it, so two overlapping runs can't race on its progress
        let name = match &playlist {
            Some(playlist) => format!("{} -> {} mapping", epg.name, playlist.name),
            None => format!("{} custom channel mapping", epg.name),
        };
        let now = app_time::to_second(app_time::now(&timezone));
        let claimed = EpgMap::query()
            .filter(EpgMap::id.eq(map.id) & EpgMap::processing.eq(false))
            .update_values(
                Values::new()
                    .set("name", name.as_str())
                    .set("uuid", batch_no.parse::<laravel::str::Uuid>()?)
                    .set("progress", 0)
                    .set("status", "processing")
                    .set("processing", true)
                    .set("mapped_at", now)
                    .set("updated_at", now),
            )
            .await?;
        if claimed == 0 {
            tracing::info!(
                "Skipping EPG map \"{}\" (ID: {}) re-fire; a mapping run is already in progress.",
                map.name,
                map.id
            );
            return Ok(());
        }
        let Some(map) = EpgMap::find(map.id).await? else {
            return Ok(());
        };

        let run = Run {
            epg: &epg,
            map: &map,
            playlist_id: playlist.as_ref().map(|playlist| playlist.id),
            batch_no,
            start,
            timezone: &timezone,
            queued_at: self.queued_at,
        };
        if let Err(error) = run.queue().await {
            run.failed(&error.to_string()).await?;
        }
        Ok(())
    }
}

/// A claimed map's run.
struct Run<'a> {
    epg: &'a Epg,
    map: &'a EpgMap,
    playlist_id: Option<i64>,
    batch_no: String,
    start: Timestamp,
    timezone: &'a TimeZone,
    queued_at: f64,
}

impl Run<'_> {
    /// The map's channels (its hand-picked channels, else its playlist's, in its groups when
    /// it names any) counted, then the mapping queued.
    async fn queue(&self) -> laravel::Result<()> {
        // `scopeEligibleForEpgMapping()`
        let eligible = col("is_vod").eq(false) & col("epg_map_enabled").eq(true);
        let scope = match (mapping::map_ids(&self.map.channels), self.playlist_id) {
            (Some(channels), _) => col("id").is_in(channels),
            (None, Some(playlist_id)) => {
                // `$playlist->channels()`
                let owned = col("playlist_id").eq(playlist_id) & col("playlist_id").is_not_null();
                match mapping::map_ids(&self.map.group_ids) {
                    Some(groups) => owned & col("group_id").is_in(groups),
                    None => owned,
                }
            }
            (None, None) => return self.without_channels().await,
        };
        let channels = || db::table("channels").filter(scope.clone() & eligible.clone());
        let total: u64 = channels().count().await?;
        let mapped: u64 = channels().filter(col("epg_channel_id").is_not_null()).count().await?;
        // The map's override replaces the channels already mapped
        let force: bool = db::table("epg_maps")
            .filter(col("id").eq(self.map.id))
            .value("override")
            .await?
            .unwrap_or(false);
        let mut remaining = channels();
        if !force {
            remaining = remaining.filter(col("epg_channel_id").is_null());
        }
        let channel_ids: Vec<i64> = remaining.pluck("id").await?;

        EpgMap::query()
            .filter(EpgMap::id.eq(self.map.id))
            .update_values(
                Values::new()
                    .set("total_channel_count", total)
                    .set("current_mapped_count", mapped)
                    .set("progress", 3)
                    .set("updated_at", app_time::to_second(app_time::now(self.timezone))),
            )
            .await?;

        let channel_count = channel_ids.len() as i64;
        let start = self
            .start
            .to_zoned_datetime(self.timezone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S.%6f%:z")
            .to_string();
        MapEpgChannels {
            options: Options {
                epg_id: self.epg.id,
                map_id: self.map.id,
                batch_no: self.batch_no.clone(),
                channel_ids,
                settings: mapping::map_settings(self.map),
                total_channels: channel_count,
                queued_at: Some(self.queued_at),
            },
            timezone: self.timezone.iana_name().map(str::to_owned),
            context: json!({
                "epg_id": self.epg.id,
                "map_id": self.map.id,
                "batch_no": self.batch_no,
                "channel_count": channel_count,
                "start": start,
                "queued_at": self.queued_at,
            }),
        }
        .dispatch()
        .await?;
        Ok(())
    }

    /// No channels and no playlist: the map fails with nothing counted.
    async fn without_channels(&self) -> laravel::Result<()> {
        let error = "No channels or playlist specified for EPG mapping.";
        tracing::error!("Error processing EPG mapping: {error}");
        EpgMap::query()
            .filter(EpgMap::id.eq(self.map.id))
            .update_values(
                Values::new()
                    .set("status", "failed")
                    .set("errors", error)
                    .set("total_channel_count", 0)
                    .set("current_mapped_count", 0)
                    .set("progress", 100)
                    .set("processing", false)
                    .set("updated_at", app_time::to_second(app_time::now(self.timezone))),
            )
            .await?;
        if let Some(user_id) = crate::notifications::existing_user(Some(self.epg.user_id)).await? {
            Notification::danger()
                .title(format!("Error processing \"{}\"", self.map.name))
                .body(error)
                .send_to(user_id)
                .await?;
        }
        Ok(())
    }

    /// The run's `catch`: the owner told, the map failed with the error.
    async fn failed(&self, message: &str) -> laravel::Result<()> {
        let title = format!("Error processing \"{}\"", self.map.name);
        tracing::error!("{title}: {message}");
        if let Some(user_id) = crate::notifications::existing_user(Some(self.epg.user_id)).await? {
            Notification::danger()
                .title(title.as_str())
                .body("Please view your notifications for details.")
                .broadcast(user_id)
                .await;
            Notification::danger()
                .title(title.as_str())
                .body(message)
                .send_to_database(user_id)
                .await?;
        }
        EpgMap::query()
            .filter(EpgMap::id.eq(self.map.id))
            .update_values(
                Values::new()
                    .set("status", "failed")
                    .set("errors", message)
                    .set("progress", 100)
                    .set("processing", false)
                    .set("updated_at", app_time::to_second(app_time::now(self.timezone))),
            )
            .await?;
        Ok(())
    }
}
