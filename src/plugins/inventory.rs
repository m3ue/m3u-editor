//! The user's playlists and channels as a plugin reads them: a playlist's settings and whether
//! it's busy, and pages of channels with their saved health and failovers. Only what's saved is
//! answered: reading never opens a stream or shows a provider's URL.

use std::collections::{HashMap, HashSet};

use laravel::db::{self, col};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::host::{Answer, Host};
use crate::models::{Channel, ChannelFailover, ChannelScrubber, Playlist, SyncRun};

/// The most channels one `channels.list` call answers, and the most with extras (`with`).
const MAX_LIST: i64 = 5000;
const MAX_LIST_WITH: i64 = 1000;

/// The most failovers one page of channels may have between them.
const MAX_FAILOVERS: usize = 10_000;

/// The channel columns a plugin reads.
const READABLE: &[&str] = &[
    "id",
    "playlist_id",
    "group_id",
    "group",
    "group_internal",
    "title",
    "title_custom",
    "name",
    "name_custom",
    "logo",
    "logo_internal",
    "logo_type",
    "channel",
    "sort",
    "enabled",
    "is_vod",
    "can_merge",
    "catchup",
    "station_id",
    "stream_id",
    "stream_id_custom",
    "tvg_shift",
    "epg_channel_id",
    "tmdb_id",
    "imdb_id",
    "year",
    "lang",
    "country",
];

/// The channel columns a `channels.list` filter's `missing` may name.
const MISSABLE: &[&str] = &[
    "station_id",
    "logo",
    "tvg_shift",
    "tmdb_id",
    "imdb_id",
    "title_custom",
    "name_custom",
    "epg_channel_id",
];

/// What's working on a playlist's channels now.
pub(super) struct Activity {
    pub syncing: bool,
    pub scrubbing: bool,
}

impl Activity {
    pub(super) async fn of(playlist: &Playlist) -> laravel::Result<Self> {
        let processing = playlist
            .processing
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|flags| flags.values().any(|flag| flag == true));
        let syncing = playlist.status == "processing"
            || processing
            || SyncRun::query()
                .filter(SyncRun::playlist_id.eq(playlist.id))
                .filter(SyncRun::status.is_in(["pending", "queued", "running"]))
                .exists()
                .await?;
        let scrubbing = ChannelScrubber::query()
            .filter(ChannelScrubber::playlist_id.eq(playlist.id))
            .filter(ChannelScrubber::processing.eq(true) | ChannelScrubber::status.eq("processing"))
            .exists()
            .await?;
        Ok(Self { syncing, scrubbing })
    }

    pub(super) fn busy(&self) -> bool {
        self.syncing || self.scrubbing
    }
}

/// The extras a channel read asks for in `with`.
#[derive(Default)]
struct With {
    scrubber_history: bool,
    health: bool,
    failovers: bool,
}

impl With {
    fn from_args(args: &Value) -> Result<Self, String> {
        let mut with = Self::default();
        let names = match args.get("with") {
            None | Some(Value::Null) => return Ok(with),
            Some(Value::Array(names)) => names,
            Some(_) => return Err("[with] must be a list.".to_owned()),
        };
        for name in names {
            match name.as_str() {
                Some("scrubber_history") => with.scrubber_history = true,
                Some("health") => with.health = true,
                Some("failovers") => with.failovers = true,
                _ => return Err(format!("Channels can't be read with {name}.")),
            }
        }
        Ok(with)
    }

    fn any(&self) -> bool {
        self.scrubber_history || self.health || self.failovers
    }
}

impl Host {
    /// One of the user's playlists: its merge settings, and whether something is working on it.
    pub(super) async fn playlist(&self, args: &Value) -> Answer {
        let id = args["id"].as_i64().ok_or("playlists.get needs an [id].")?;
        let playlist = self.owned_playlist(id).await?;
        let activity = Activity::of(&playlist).await.map_err(|error| error.to_string())?;
        let merge = playlist.auto_merge_config.clone().unwrap_or_default();
        let on = |key: &str| merge[key].as_bool().unwrap_or(false);
        Ok(json!({
            "id": playlist.id,
            "name": playlist.name,
            "uuid": playlist.uuid,
            "status": playlist.status,
            "synced": playlist.synced,
            "syncing": activity.syncing,
            "scrubbing": activity.scrubbing,
            "auto_merge": {
                "enabled": playlist.auto_merge_channels_enabled,
                "deactivate_failovers": playlist.auto_merge_deactivate_failover,
                "prefer_catchup_as_primary": on("prefer_catchup_as_primary"),
                "check_resolution": on("check_resolution"),
            },
        }))
    }

    pub(super) async fn list_channels(&self, args: &Value) -> Answer {
        let Some(playlist_id) = args.get("playlist_id").and_then(Value::as_i64) else {
            return Err("channels.list needs a [playlist_id].".to_owned());
        };
        self.owned_playlist(playlist_id).await?;
        let with = With::from_args(args)?;
        let mut query =
            Channel::query().filter(Channel::playlist_id.eq(playlist_id) & Channel::is_aio_failover_clone.eq(false));
        if let Some(enabled) = args.get("enabled").and_then(Value::as_bool) {
            query = query.filter(Channel::enabled.eq(enabled));
        }
        if let Some(is_vod) = args.get("is_vod").and_then(Value::as_bool) {
            query = query.filter(Channel::is_vod.eq(is_vod));
        }
        if let Some(group_id) = args.get("group_id").and_then(Value::as_i64) {
            query = query.filter(Channel::group_id.eq(group_id));
        }
        if let Some(column) = args.get("missing").and_then(Value::as_str) {
            if !MISSABLE.contains(&column) {
                return Err(format!("channels.list can't filter on a missing [{column}]."));
            }
            query = if column == "epg_channel_id" {
                query.filter(col(column).is_null())
            } else {
                query.filter(col(column).is_null() | col(column).eq(""))
            };
        }
        if let Some(after) = args.get("after_id").and_then(Value::as_i64) {
            query = query.filter(Channel::id.gt(after));
        }
        let most = if with.any() { MAX_LIST_WITH } else { MAX_LIST };
        let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(most).clamp(1, most);
        let channels = query
            .order_by(Channel::id.asc())
            .limit(limit as u64)
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(Value::Array(self.channel_rows(channels, &with).await?))
    }

    /// One of the user's channels, or null.
    pub(super) async fn get_channel(&self, args: &Value) -> Answer {
        let user = self.user()?;
        let id = args["id"].as_i64().ok_or("channels.get needs an [id].")?;
        let with = With::from_args(args)?;
        let channel = Channel::query()
            .filter(Channel::id.eq(id) & Channel::user_id.eq(user) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await
            .map_err(|error| error.to_string())?;
        Ok(self.channel_rows(channel, &with).await?.pop().unwrap_or(Value::Null))
    }

    async fn channel_rows(&self, channels: Vec<Channel>, with: &With) -> Result<Vec<Value>, String> {
        let failed = if with.scrubber_history {
            self.scrubber_failures(&channels).await?
        } else {
            HashSet::new()
        };
        let mut failovers = if with.failovers {
            self.failovers(&channels).await?
        } else {
            HashMap::new()
        };
        Ok(channels
            .into_iter()
            .map(|channel| {
                let full = serde_json::to_value(&channel).unwrap_or_default();
                let mut row: Map<String, Value> = READABLE
                    .iter()
                    .map(|column| ((*column).to_owned(), full.get(*column).cloned().unwrap_or(Value::Null)))
                    .collect();
                row.insert("fingerprint".to_owned(), fingerprint(&channel).into());
                if with.health {
                    row.insert("health".to_owned(), health(&channel));
                }
                if with.scrubber_history {
                    row.insert(
                        "failed_in_retained_logs".to_owned(),
                        failed.contains(&channel.id).into(),
                    );
                }
                if with.failovers {
                    let ids = failovers.remove(&channel.id).unwrap_or_default();
                    row.insert("failover_ids".to_owned(), ids.into());
                }
                Value::Object(row)
            })
            .collect())
    }

    /// Both reads cover at most one playlist. A retained failure can outlive
    /// a recovery and doesn't tell us whether the scrubber disabled the channel.
    async fn scrubber_failures(&self, channels: &[Channel]) -> Result<HashSet<i64>, String> {
        let Some(playlist) = channels.first().and_then(|channel| channel.playlist_id) else {
            return Ok(HashSet::new());
        };
        let user = self.user()?;
        let logs = db::table("channel_scrubber_logs")
            .select(["id"])
            .filter(col("user_id").eq(user) & col("playlist_id").eq(playlist));
        let ids = channels
            .iter()
            .filter(|channel| channel.user_id == Some(user))
            .map(|channel| channel.id);
        let failed = db::table("channel_scrubber_log_channels")
            .filter(col("channel_scrubber_log_id").is_in(logs) & col("channel_id").is_in(ids))
            .distinct()
            .pluck::<i64>("channel_id")
            .await
            .map_err(|error| error.to_string())?;
        Ok(failed.into_iter().collect())
    }

    /// The channels' failovers in the order they're tried.
    async fn failovers(&self, channels: &[Channel]) -> Result<HashMap<i64, Vec<i64>>, String> {
        let user = self.user()?;
        let backups = db::table("channels")
            .select(["id"])
            .filter(col("user_id").eq(user) & col("is_aio_failover_clone").eq(false));
        let links = ChannelFailover::query()
            .filter(ChannelFailover::user_id.eq(user))
            .filter(ChannelFailover::channel_id.is_in(channels.iter().map(|channel| channel.id)))
            .filter(col("channel_failover_id").is_in(backups))
            .order_by(ChannelFailover::sort.asc())
            .order_by(ChannelFailover::id.asc())
            .limit(MAX_FAILOVERS as u64 + 1)
            .get()
            .await
            .map_err(|error| error.to_string())?;
        if links.len() > MAX_FAILOVERS {
            return Err("Those channels have too many failovers. Ask for a smaller page.".to_owned());
        }
        let mut failovers: HashMap<i64, Vec<i64>> = HashMap::new();
        for link in links {
            failovers
                .entry(link.channel_id)
                .or_default()
                .push(link.channel_failover_id);
        }
        Ok(failovers)
    }
}

/// Changes when the provider puts another stream behind the channel (a reused stream ID),
/// without showing the provider's own key.
fn fingerprint(channel: &Channel) -> String {
    let identity = json!([channel.id, channel.source_id, channel.stream_id]);
    hex::encode(Sha256::digest(identity.to_string().as_bytes()))
}

/// What the last scrubber run and probe saved. `live` is null for a channel never scrubbed.
fn health(channel: &Channel) -> Value {
    let video = channel
        .stream_stats
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| &entry["stream"])
        .find(|stream| stream["codec_type"] == "video")
        .map(|stream| json!({"width": stream["width"], "height": stream["height"], "codec": stream["codec_name"]}));
    json!({
        "live": channel.last_scrubber_live,
        "scrubbed_at": channel.last_scrubbed_at,
        "probe_enabled": channel.probe_enabled,
        "probed_at": channel.stream_stats_probed_at,
        "video": video,
    })
}
