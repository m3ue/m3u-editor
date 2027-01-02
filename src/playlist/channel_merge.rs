//! `App\Jobs\MergeChannels`: link channels that carry the same stream (by stream id or TMDB
//! id, by normalized name, or by the playlist's regex patterns) as failovers of one master
//! channel, chosen by playlist priority, resolution and the weighted scoring options.
//!
//! The sync pipeline builds the job here ([`AutoMerge`], `SyncListener::getMergeJob()`); the
//! editor's merge actions build it and send its properties. This runs `handle()` and returns
//! the counts for the editor's notification.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use laravel::db::{Builder, Values};
use laravel::model::{create, update};
use laravel::stream::TryStreamExt;
use laravel::time::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models;
use crate::playlist::stream_probe;
use crate::support::{app_time, json, numbers, pcre::Pattern, strings};

const DEFAULT_PRIORITY_ORDER: [&str; 6] = [
    "playlist_priority",
    "group_priority",
    "catchup_support",
    "resolution",
    "codec",
    "keyword_match",
];

/// `MergeChannels`' constructor arguments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub user_id: i64,
    /// The playlist whose auto-merge this is, which owns the links it makes. None for a merge
    /// run by hand, whose links no later merge removes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge_playlist_id: Option<i64>,
    /// Playlist ids, or `{playlist_failover_id}` objects, in priority order.
    #[serde(default)]
    pub playlists: Vec<Value>,
    /// The preferred playlist (0 when none).
    #[serde(default)]
    pub playlist_id: i64,
    #[serde(default)]
    pub check_resolution: bool,
    #[serde(default)]
    pub deactivate_failover_channels: bool,
    #[serde(default)]
    pub force_complete_remerge: bool,
    #[serde(default)]
    pub prefer_catchup_as_primary: bool,
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default)]
    pub weighted_config: Option<Value>,
    #[serde(default)]
    pub new_channels_only: Option<bool>,
    #[serde(default)]
    pub regex_patterns: Option<Vec<Value>>,
    #[serde(default)]
    pub fallback_merge_config: Option<Value>,
    #[serde(default = "default_content_type")]
    pub content_type: String,
    #[serde(default = "default_merge_key")]
    pub merge_key: String,
    #[serde(default)]
    pub scrubber_aware_master_selection: bool,
}

/// A playlist's auto-merge settings: `auto_merge_config` and the columns beside it.
pub struct AutoMerge<'a> {
    pub playlist_id: i64,
    pub user_id: i64,
    /// `auto_merge_config ?? []`.
    pub config: &'a Value,
    pub deactivate_failover: bool,
}

impl AutoMerge<'_> {
    fn setting(&self, key: &str) -> Option<&Value> {
        self.config.get(key).filter(|value| !value.is_null())
    }

    fn flag(&self, key: &str, default: bool) -> bool {
        self.setting(key).map_or(default, json::truthy)
    }

    /// `SyncListener::mergesVod()`.
    pub fn merges_vod(&self) -> bool {
        self.flag("merge_vod", false)
    }

    /// `SyncListener::mergesSeries()`.
    pub fn merges_series(&self) -> bool {
        self.flag("merge_series", false)
    }

    /// `SyncListener::mergeSources()`: this playlist and its failover playlists (as
    /// `{playlist_failover_id}`), and the playlist preferred as master.
    pub fn sources(&self) -> (Vec<Value>, i64) {
        let mut playlists = vec![serde_json::json!({"playlist_failover_id": self.playlist_id})];
        for failover in self
            .setting("failover_playlists")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = if failover.is_array() || failover.is_object() {
                failover.get("playlist_failover_id").cloned().unwrap_or(Value::Null)
            } else {
                failover.clone()
            };
            // `$failoverId != $playlist->id`, loosely
            if json::truthy(&id) && json::int(&id) != self.playlist_id {
                playlists.push(serde_json::json!({"playlist_failover_id": id}));
            }
        }
        let preferred = self
            .setting("preferred_playlist_id")
            .filter(|id| json::truthy(id))
            .map_or(self.playlist_id, json::int);
        (playlists, preferred)
    }

    /// `SyncListener::getMergeJob()` for `content_type` (live or vod).
    pub fn channel_merge(&self, content_type: &str) -> Options {
        let (playlists, playlist_id) = self.sources();
        let merge_key = match content_type {
            "vod" => self.setting("merge_key").map(json::to_string),
            _ => None,
        };
        Options {
            user_id: self.user_id,
            auto_merge_playlist_id: Some(self.playlist_id),
            playlists,
            playlist_id,
            check_resolution: self.flag("check_resolution", false),
            deactivate_failover_channels: self.deactivate_failover,
            force_complete_remerge: self.flag("force_complete_remerge", false),
            prefer_catchup_as_primary: self.flag("prefer_catchup_as_primary", false),
            group_id: None,
            weighted_config: self.weighted_config(),
            new_channels_only: Some(self.flag("new_channels_only", true)),
            regex_patterns: self
                .setting("regex_patterns")
                .filter(|patterns| json::truthy(patterns))
                .and_then(Value::as_array)
                .cloned(),
            fallback_merge_config: self.flag("fallback_name_matching_enabled", false).then(|| {
                serde_json::json!({
                    "enabled": true,
                    "mode": self.setting("fallback_name_matching_mode").cloned().unwrap_or_else(|| "normalized_name".into()),
                    "alias_rules": self.setting("fallback_alias_rules").cloned().unwrap_or_else(|| serde_json::json!([])),
                })
            }),
            content_type: if content_type == "vod" { "vod" } else { "live" }.to_owned(),
            // The constructor keeps a known key, and TMDB only for VOD
            merge_key: match merge_key.as_deref() {
                Some("tmdb_id") => "tmdb_id",
                _ => "stream_id",
            }
            .to_owned(),
            scrubber_aware_master_selection: self.flag("scrubber_aware_master_selection", false),
        }
    }

    /// `SyncListener::buildWeightedConfig()`: none (the legacy behavior) unless a weighted
    /// option is set.
    fn weighted_config(&self) -> Option<Value> {
        let filled = |key: &str| self.setting(key).is_some_and(json::truthy);
        let weighted = filled("priority_attributes")
            || filled("group_priorities")
            || filled("priority_keywords")
            || self.setting("prefer_codec").is_some()
            || filled("exclude_disabled_groups");
        weighted.then(|| {
            serde_json::json!({
                "priority_attributes": self.setting("priority_attributes"),
                "group_priorities": self.setting("group_priorities").cloned().unwrap_or_else(|| serde_json::json!([])),
                "priority_keywords": self.setting("priority_keywords").cloned().unwrap_or_else(|| serde_json::json!([])),
                "prefer_codec": self.setting("prefer_codec"),
                "exclude_disabled_groups": self.setting("exclude_disabled_groups").cloned().unwrap_or(Value::Bool(false)),
            })
        })
    }

    /// `SyncListener::getSeriesMergeJob()`, when the playlist merges series.
    pub fn series_merge(&self) -> Option<super::series_merge::Options> {
        if !self.merges_series() {
            return None;
        }
        let (playlists, playlist_id) = self.sources();
        // `MergeEpisodes::resolveMergePlaylistIds()`: the preferred playlist first
        let mut playlist_ids: Vec<i64> = Vec::new();
        let ids = std::iter::once(Value::from(playlist_id))
            .filter(|_| playlist_id != 0)
            .chain(playlists.iter().map(|item| item["playlist_failover_id"].clone()));
        for id in ids.filter(json::truthy).map(|id| json::int(&id)) {
            if !playlist_ids.contains(&id) {
                playlist_ids.push(id);
            }
        }
        Some(super::series_merge::Options {
            user_id: self.user_id,
            playlist_ids,
            deactivate_failover_episodes: false,
            force_complete_remerge: false,
        })
    }
}

fn default_content_type() -> String {
    "live".into()
}

fn default_merge_key() -> String {
    "stream_id".into()
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub processed: u64,
    pub deactivated: u64,
    /// Whether any channel's `enabled` changed (the Channel observer's Plex DVR sync).
    pub enabled_changed: bool,
}

/// The channel columns the merge reads.
#[derive(Debug, Clone)]
struct Channel {
    id: i64,
    playlist_id: Option<i64>,
    group_id: Option<i64>,
    title: Option<String>,
    title_custom: Option<String>,
    name: Option<String>,
    name_custom: Option<String>,
    stream_id: Option<String>,
    stream_id_custom: Option<String>,
    url: Option<String>,
    url_custom: Option<String>,
    /// `decimal:4`, compared numerically
    sort: Option<f64>,
    catchup: Option<String>,
    enabled: bool,
    last_scrubber_live: Option<bool>,
    /// `None` when the query didn't select it (the regex pass), which makes PHP probe.
    stream_stats: Option<String>,
    tmdb_key: Option<i64>,
}

impl Channel {
    /// The merge's view of a channel model. `with_stats` false leaves `stream_stats` unread, as
    /// PHP's regex pass selects columns without it (which makes PHP probe).
    fn from_model(channel: models::Channel, with_stats: bool, with_tmdb: bool) -> Self {
        let tmdb_key = if with_tmdb { tmdb_id(&channel) } else { None };
        Channel {
            id: channel.id,
            playlist_id: channel.playlist_id,
            group_id: channel.group_id,
            title: channel.title,
            title_custom: channel.title_custom,
            name: channel.name,
            name_custom: channel.name_custom,
            stream_id: channel.stream_id,
            stream_id_custom: channel.stream_id_custom,
            url: channel.url,
            url_custom: channel.url_custom,
            sort: channel.sort.and_then(|sort| sort.to_f64()),
            catchup: channel.catchup,
            enabled: channel.enabled.unwrap_or(false),
            last_scrubber_live: channel.last_scrubber_live,
            stream_stats: if with_stats {
                channel.stream_stats.map(|stats| stats.to_string())
            } else {
                None
            },
            tmdb_key,
        }
    }

    /// `$channel->sort ?? 999999`
    fn sort_or_last(&self) -> f64 {
        self.sort.unwrap_or(999_999.0)
    }

    fn has_catchup(&self) -> bool {
        self.catchup.as_deref().is_some_and(|catchup| !strings::falsy(catchup))
    }
}

/// `Channel::getTmdbId()`: the column (cast to int, so a non-numeric value is 0), else the
/// TMDB ids in `info` or `movie_data`.
fn tmdb_id(channel: &models::Channel) -> Option<i64> {
    if let Some(column) = &channel.tmdb_id {
        return Some(numbers::int(column));
    }
    let (info, movie) = (channel.info.as_ref(), channel.movie_data.as_ref());
    [
        info.and_then(|info| info.get("tmdb_id")),
        info.and_then(|info| info.get("tmdb")),
        movie.and_then(|movie| movie.get("tmdb_id")),
        movie.and_then(|movie| movie.get("tmdb")),
    ]
    .into_iter()
    .flatten()
    .find(|value| !value.is_null())
    .map(|value| match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::Bool(bool) => i64::from(*bool),
        other => numbers::int(&json::to_string(other)),
    })
}

struct Merge<'a> {
    probe_missing: bool,
    options: &'a Options,
    timezone: TimeZone,
    playlist_ids: Vec<i64>,
    playlist_priority: HashMap<i64, i64>,
    group_priority: HashMap<i64, i64>,
    disabled_group_ids: Vec<i64>,
    existing_failover_ids: HashSet<i64>,
    existing_master_ids: HashSet<i64>,
    priority_order: Vec<String>,
    /// Successful probes, as PHP keeps them on the (shared) model instance.
    probed: HashMap<i64, String>,
    /// `enabled` changes made this run, which later reads of the same channel see.
    enabled: HashMap<i64, bool>,
    /// The (master, failover) links this run made or kept, and whether a regex pattern did.
    linked: HashMap<(i64, i64), bool>,
    /// The channels of groups no master could be picked for, whose links stay as they are.
    unresolved: HashSet<i64>,
    counts: Counts,
}

pub async fn merge(options: &Options, timezone: &TimeZone) -> laravel::Result<Counts> {
    let mut merge = prepare(options, timezone);
    merge.run().await?;
    Ok(merge.counts)
}

fn prepare<'a>(options: &'a Options, timezone: &TimeZone) -> Merge<'a> {
    // Unified playlist ids, the preferred playlist first
    let mut ids: Vec<i64> = options
        .playlists
        .iter()
        .map(|item| match item {
            Value::Object(map) => map.get("playlist_failover_id").cloned().unwrap_or(Value::Null),
            other => other.clone(),
        })
        .map(|id| numbers::int(&json::to_string(&id)))
        .collect();
    if options.playlist_id != 0 {
        ids.insert(0, options.playlist_id);
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
    let playlist_priority = ids.iter().enumerate().map(|(index, id)| (*id, index as i64)).collect();

    Merge {
        options,
        probe_missing: true,
        timezone: timezone.clone(),
        playlist_ids: ids,
        playlist_priority,
        group_priority: HashMap::new(),
        disabled_group_ids: Vec::new(),
        existing_failover_ids: HashSet::new(),
        existing_master_ids: HashSet::new(),
        priority_order: priority_order(options.weighted_config.as_ref()),
        probed: HashMap::new(),
        enabled: HashMap::new(),
        counts: Counts::default(),
        linked: HashMap::new(),
        unresolved: HashSet::new(),
    }
}

/// Rank an explicitly confirmed live service using the playlist's own settings.
/// A preview and its matching write must both use only the saved measurements.
pub(crate) async fn rank_live(
    playlist: &models::Playlist,
    channels: Vec<models::Channel>,
    timezone: &TimeZone,
) -> laravel::Result<(i64, Vec<i64>)> {
    let config = playlist.auto_merge_config.clone().unwrap_or_default();
    let mut options = super::sync_pipeline::auto_merge(playlist, playlist.auto_merge_deactivate_failover, &config)
        .channel_merge("live");
    options.playlists.clear();
    options.playlist_id = playlist.id;
    options.scrubber_aware_master_selection = true;
    let mut merge = prepare(&options, timezone);
    merge.probe_missing = false;
    merge.initialize_caches().await?;
    let group: Vec<_> = channels
        .into_iter()
        .map(|channel| Channel::from_model(channel, true, false))
        .collect();
    // The caller has explicitly admitted these candidates, including recovering backups.
    merge
        .existing_failover_ids
        .extend(group.iter().map(|channel| channel.id));
    let master = merge
        .select_master(&group)
        .await?
        .ok_or_else(|| laravel::Error::msg("No eligible live primary."))?;
    let peers = group.into_iter().filter(|channel| channel.id != master.id).collect();
    let peers = merge.filter_failover_candidates(peers, &master);
    let backups = merge.sort_failovers(peers).await?;
    Ok((master.id, backups.into_iter().map(|channel| channel.id).collect()))
}

/// `getPriorityOrder()`
fn priority_order(config: Option<&Value>) -> Vec<String> {
    let default = || {
        DEFAULT_PRIORITY_ORDER
            .iter()
            .map(|attribute| attribute.to_string())
            .collect()
    };
    let Some(Value::Array(raw)) = config.and_then(|config| config.get("priority_attributes")) else {
        return default();
    };
    if raw.is_empty() {
        return default();
    }
    let mut normalized: Vec<String> = Vec::new();
    for item in raw {
        let attribute = match item {
            Value::Object(map) => map.get("attribute"),
            other => Some(other),
        };
        let Some(Value::String(attribute)) = attribute else {
            continue;
        };
        let attribute = strings::trim(attribute);
        if DEFAULT_PRIORITY_ORDER.contains(&attribute) && !normalized.iter().any(|existing| existing == attribute) {
            normalized.push(attribute.to_string());
        }
    }
    if normalized.is_empty() { default() } else { normalized }
}

impl Merge<'_> {
    async fn run(&mut self) -> laravel::Result<()> {
        let options = self.options;
        self.initialize_caches().await?;

        let owned = self.owned_failovers().await?;
        self.existing_failover_ids = owned.iter().map(|(_, failover)| *failover).collect();
        self.existing_master_ids = owned.iter().map(|(master, _)| *master).collect();
        let existing_failover_ids: Vec<i64> = owned.iter().map(|(_, failover)| *failover).collect();
        let exclude_existing = !existing_failover_ids.is_empty()
            && !options.force_complete_remerge
            && !options.deactivate_failover_channels;

        // Pass 1: the stream id (or TMDB id) merge key, in id order so new links get stable ids
        let tmdb = self.uses_tmdb();
        let mut query = self.optional_filters(self.channels(), exclude_existing, &existing_failover_ids, true);
        if !tmdb {
            query = query.filter(models::Channel::stream_id_custom.ne("") | models::Channel::stream_id.ne(""));
        }
        let mut groups: Vec<(String, Vec<Channel>)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for model in query.order_by(models::Channel::id.asc()).get().await? {
            let channel = Channel::from_model(model, true, tmdb);
            let Some(key) = self.merge_key(&channel) else { continue };
            let at = *index.entry(key.clone()).or_insert_with(|| {
                groups.push((key, Vec::new()));
                groups.len() - 1
            });
            groups[at].1.push(channel);
        }
        self.process_groups(groups.into_iter().map(|(_, channels)| channels).collect())
            .await?;

        // Pass 2: opt-in fallback matching on normalized names, for channels without stream ids
        if let Some(config) = options
            .fallback_merge_config
            .as_ref()
            .filter(|config| json::truthy(&config["enabled"]))
        {
            let query = self
                .optional_filters(self.channels(), exclude_existing, &existing_failover_ids, true)
                .filter(models::Channel::stream_id_custom.is_null() | models::Channel::stream_id_custom.eq(""))
                .filter(models::Channel::stream_id.is_null() | models::Channel::stream_id.eq(""));
            let matcher = FallbackMatcher::new(config);
            let mut groups: Vec<(String, Vec<Channel>)> = Vec::new();
            let mut index: HashMap<String, usize> = HashMap::new();
            for model in query.order_by(models::Channel::id.asc()).get().await? {
                let channel = Channel::from_model(model, true, false);
                let Some(key) = matcher.key_for(&channel) else { continue };
                let at = *index.entry(key.clone()).or_insert_with(|| {
                    groups.push((key, Vec::new()));
                    groups.len() - 1
                });
                groups[at].1.push(channel);
            }
            self.process_groups(groups.into_iter().map(|(_, channels)| channels).collect())
                .await?;
        }

        // Pass 3: the playlist's regex patterns
        self.regex_merges().await?;
        self.remove_stale_links().await
    }

    /// After a full auto-merge, the links it made on an earlier run and no longer makes (the
    /// provider reused a stream id, say) go, so a channel doesn't fail over to another one. Those
    /// a regex pattern no longer matches are marked so.
    async fn remove_stale_links(&self) -> laravel::Result<()> {
        use models::ChannelFailover as Link;
        let options = self.options;
        let Some(owner) = options.auto_merge_playlist_id else {
            return Ok(());
        };
        if !options.force_complete_remerge
            || options.new_channels_only == Some(true)
            || options.group_id.is_some_and(|id| id != 0)
        {
            return Ok(());
        }
        let merged = || self.channels().select_column(models::Channel::id);
        let mut pages = Link::query()
            .filter(Link::user_id.eq(options.user_id) & Link::auto_merge_playlist_id.eq(owner))
            .filter(Link::channel_id.is_in(merged()) & Link::channel_failover_id.is_in(merged()))
            .chunk_by_id(1000);
        while let Some(page) = pages.try_next().await? {
            let stale: Vec<i64> = page
                .iter()
                .filter(|link| {
                    !self.linked.contains_key(&(link.channel_id, link.channel_failover_id))
                        && !self.unresolved.contains(&link.channel_id)
                        && !self.unresolved.contains(&link.channel_failover_id)
                })
                .map(|link| link.id)
                .collect();
            // Links a pattern matched before, and only their stream ids do now
            let unmatched: Vec<i64> = page
                .iter()
                .filter(|link| {
                    link.regex_matched && self.linked.get(&(link.channel_id, link.channel_failover_id)) == Some(&false)
                })
                .map(|link| link.id)
                .collect();
            if !unmatched.is_empty() {
                Link::query()
                    .filter(Link::id.is_in(unmatched))
                    .update_values(Values::new().set("regex_matched", false))
                    .await?;
            }
            if !stale.is_empty() {
                Link::query()
                    .filter(Link::id.is_in(stale) & Link::auto_merge_playlist_id.eq(owner))
                    .delete()
                    .await?;
            }
        }
        Ok(())
    }

    fn uses_tmdb(&self) -> bool {
        self.options.content_type == "vod" && self.options.merge_key == "tmdb_id"
    }

    /// `Channel::where('user_id')->eligibleForMerge()->whereIn('playlist_id')` plus the
    /// content type scope and the global scope excluding AIOStreams failover clones.
    fn channels(&self) -> Builder<models::Channel> {
        use models::Channel as Model;
        let content = if self.options.content_type == "vod" {
            Model::is_vod.eq(true)
        } else {
            Model::is_vod.eq(false) | Model::is_vod.is_null()
        };
        Model::query()
            .filter(Model::user_id.eq(self.options.user_id))
            .filter(Model::aio_integration_id.is_null() & Model::can_merge.eq(true))
            .filter(Model::playlist_id.is_in(self.playlist_ids.iter().copied()))
            .filter(content)
            .filter(Model::is_aio_failover_clone.eq(false))
    }

    fn optional_filters(
        &self,
        mut query: Builder<models::Channel>,
        exclude_existing: bool,
        existing: &[i64],
        new_only: bool,
    ) -> Builder<models::Channel> {
        use models::Channel as Model;
        if let Some(group_id) = self.options.group_id.filter(|id| *id != 0) {
            query = query.filter(Model::group_id.eq(group_id));
        }
        if exclude_existing {
            query = query.filter(Model::id.is_not_in(existing.iter().copied()));
        }
        if new_only && self.options.new_channels_only == Some(true) {
            query = query.filter(Model::new.eq(true));
        }
        query
    }

    /// `getChannelMergeKey()`
    fn merge_key(&self, channel: &Channel) -> Option<String> {
        if self.uses_tmdb() {
            return channel.tmdb_key.filter(|id| *id != 0).map(|id| format!("tmdb:{id}"));
        }
        let stream_id = channel
            .stream_id_custom
            .as_deref()
            .filter(|value| !strings::falsy(value))
            .or(channel.stream_id.as_deref())
            .unwrap_or("");
        let stream_id = strings::trim(stream_id);
        (!stream_id.is_empty()).then(|| format!("stream:{}", stream_id.to_ascii_lowercase()))
    }

    /// `initializeCaches()`
    async fn initialize_caches(&mut self) -> laravel::Result<()> {
        if let Some(Value::Array(priorities)) = self
            .options
            .weighted_config
            .as_ref()
            .and_then(|config| config.get("group_priorities"))
        {
            for priority in priorities {
                let group = numbers::int(&json::to_string(&priority["group_id"]));
                let weight = numbers::int(&json::to_string(&priority["weight"]));
                self.group_priority.insert(group, weight);
            }
        }
        let exclude = self
            .options
            .weighted_config
            .as_ref()
            .is_some_and(|config| json::truthy(&config["exclude_disabled_groups"]));
        if exclude && !self.playlist_ids.is_empty() {
            self.disabled_group_ids = models::Group::query()
                .filter(models::Group::playlist_id.is_in(self.playlist_ids.iter().copied()))
                .filter(models::Group::enabled.eq(false) & models::Group::deleted_at.is_null())
                .pluck(models::Group::id)
                .await?;
        }
        Ok(())
    }

    /// `mergeOwnedFailoversQuery()`: links whose master and failover both belong to the merge
    /// (`whereHas` on both channels, the clone scope included).
    fn owned_failovers_query(&self) -> Builder<models::ChannelFailover> {
        use models::ChannelFailover as Link;
        let merged = || {
            models::Channel::query()
                .filter(models::Channel::playlist_id.is_in(self.playlist_ids.iter().copied()))
                .filter(models::Channel::is_aio_failover_clone.eq(false))
                .select_column(models::Channel::id)
        };
        Link::query()
            .filter(Link::user_id.eq(self.options.user_id))
            .filter(Link::channel_id.is_in(merged()))
            .filter(Link::channel_failover_id.is_in(merged()))
    }

    async fn owned_failovers(&self) -> laravel::Result<Vec<(i64, i64)>> {
        Ok(self
            .owned_failovers_query()
            .get()
            .await?
            .into_iter()
            .map(|link| (link.channel_id, link.channel_failover_id))
            .collect())
    }

    /// `processGroupedChannels()`
    async fn process_groups(&mut self, groups: Vec<Vec<Channel>>) -> laravel::Result<()> {
        for group in groups {
            if group.len() <= 1 {
                continue;
            }
            self.link_group(group, false).await?;
        }
        Ok(())
    }

    /// Pick the master of a matched group and link the rest as its failovers. Regex matches
    /// continue the master's existing failover numbering.
    async fn link_group(&mut self, group: Vec<Channel>, continue_sort: bool) -> laravel::Result<()> {
        let group: Vec<Channel> = group.into_iter().map(|channel| self.current(channel)).collect();
        let Some(master) = self.select_master(&group).await? else {
            self.unresolved.extend(group.iter().map(|channel| channel.id));
            return Ok(());
        };
        self.prepare_master(&master).await?;

        let mut sort_order: i64 = if continue_sort {
            let max: Option<i32> = models::ChannelFailover::query()
                .filter(models::ChannelFailover::channel_id.eq(master.id))
                .max(models::ChannelFailover::sort)
                .await?
                .flatten();
            i64::from(max.unwrap_or(0)) + 1
        } else {
            1
        };

        let candidates: Vec<Channel> = group
            .iter()
            .filter(|channel| channel.id != master.id)
            .cloned()
            .collect();
        let candidates = self.filter_failover_candidates(candidates, &master);
        let failovers = self.sort_failovers(candidates).await?;

        for failover in failovers {
            self.link(master.id, failover.id, sort_order, continue_sort).await?;
            sort_order += 1;

            if self.options.deactivate_failover_channels && self.enabled_now(&failover) {
                self.set_enabled(failover.id, false).await?;
                self.counts.deactivated += 1;
            }
            self.counts.processed += 1;
        }
        Ok(())
    }

    /// A channel as this run last left it (`enabled` changes, successful probes).
    fn current(&self, mut channel: Channel) -> Channel {
        if let Some(enabled) = self.enabled.get(&channel.id) {
            channel.enabled = *enabled;
        }
        channel
    }

    fn enabled_now(&self, channel: &Channel) -> bool {
        self.enabled.get(&channel.id).copied().unwrap_or(channel.enabled)
    }

    /// `$channel->update(['enabled' => …])`
    async fn set_enabled(&mut self, id: i64, enabled: bool) -> laravel::Result<()> {
        update!(models::Channel::query().filter(models::Channel::id.eq(id)) {
            enabled: Some(enabled),
            updated_at: Some(app_time::now(&self.timezone)),
        })
        .await?;
        self.enabled.insert(id, enabled);
        self.counts.enabled_changed = true;
        Ok(())
    }

    async fn link(&mut self, master: i64, failover: i64, sort: i64, regex: bool) -> laravel::Result<()> {
        *self.linked.entry((master, failover)).or_default() |= regex;
        LinkWriter {
            user_id: self.options.user_id,
            auto_merge_playlist_id: self.options.auto_merge_playlist_id,
            now: app_time::now(&self.timezone),
        }
        .save(master, failover, sort, regex)
        .await
    }
}

/// Both a playlist merge and an explicitly selected live service save links
/// through the same ownership and legacy adoption rules.
pub(crate) struct LinkWriter {
    pub user_id: i64,
    pub auto_merge_playlist_id: Option<i64>,
    pub now: Timestamp,
}

impl LinkWriter {
    pub(crate) async fn save(&self, master: i64, failover: i64, sort: i64, regex: bool) -> laravel::Result<()> {
        use models::ChannelFailover as Link;
        let now = self.now;
        let existing = Link::query()
            .filter(Link::channel_id.eq(master) & Link::channel_failover_id.eq(failover))
            .first()
            .await?;
        match existing {
            Some(mut link) => {
                // A link from before they had an owner is this merge's from here on. One with
                // metadata came through the API or AIOStreams
                if link.can_adopt()
                    && let Some(owner) = self.auto_merge_playlist_id
                {
                    Link::query()
                        .filter(Link::channel_id.eq(master) & Link::channel_failover_id.eq(failover))
                        .filter(Link::origin_unknown.eq(true) & Link::metadata.is_null())
                        .filter(Link::auto_merge_playlist_id.is_null())
                        .update_values(
                            Values::new()
                                .set("auto_merge_playlist_id", owner)
                                .set("origin_unknown", false)
                                .set("updated_at", now),
                        )
                        .await?;
                }
                if regex && !link.regex_matched {
                    Link::query()
                        .filter(Link::id.eq(link.id))
                        .update_values(Values::new().set("regex_matched", true))
                        .await?;
                }
                if link.user_id != self.user_id || link.sort != Some(sort as i32) {
                    link.update()
                        .user_id(self.user_id)
                        .sort(Some(sort as i32))
                        .updated_at(Some(now))
                        .await?;
                }
            }
            None => {
                create!(Link {
                    channel_id: master,
                    channel_failover_id: failover,
                    user_id: self.user_id,
                    sort: Some(sort as i32),
                    auto_merge_playlist_id: self.auto_merge_playlist_id,
                    regex_matched: regex,
                    created_at: now,
                    updated_at: now,
                })
                .await?;
            }
        }
        Ok(())
    }
}

impl Merge<'_> {
    /// `prepareSelectedMaster()`: the master stops being anyone's failover in this merge, and
    /// is enabled when it may be.
    async fn prepare_master(&mut self, master: &Channel) -> laravel::Result<()> {
        self.owned_failovers_query()
            .filter(models::ChannelFailover::channel_failover_id.eq(master.id))
            .delete()
            .await?;

        if self.should_enable_master(master) {
            self.set_enabled(master.id, true).await?;
        }
        Ok(())
    }

    fn should_enable_master(&self, master: &Channel) -> bool {
        if self.enabled_now(master) {
            return false;
        }
        if master
            .group_id
            .is_some_and(|group| self.disabled_group_ids.contains(&group))
        {
            return false;
        }
        if !self.options.scrubber_aware_master_selection {
            return true;
        }
        if master.last_scrubber_live == Some(false) {
            return false;
        }
        self.in_existing_topology(master)
    }

    fn in_existing_topology(&self, channel: &Channel) -> bool {
        self.existing_failover_ids.contains(&channel.id) || self.existing_master_ids.contains(&channel.id)
    }

    /// `selectMasterChannel()`
    async fn select_master(&mut self, group: &[Channel]) -> laravel::Result<Option<Channel>> {
        let eligible: Vec<Channel> = group
            .iter()
            .filter(|channel| {
                self.disabled_group_ids.is_empty()
                    || !channel
                        .group_id
                        .is_some_and(|group| self.disabled_group_ids.contains(&group))
            })
            .cloned()
            .collect();
        if eligible.is_empty() {
            return Ok(None);
        }

        let eligible: Vec<Channel> = if self.options.scrubber_aware_master_selection {
            eligible
                .into_iter()
                .filter(|channel| {
                    channel.last_scrubber_live != Some(false)
                        && (self.enabled_now(channel) || self.in_existing_topology(channel))
                })
                .collect()
        } else {
            eligible
        };
        if eligible.is_empty() {
            return Ok(None);
        }

        if self.options.weighted_config.is_some() {
            self.select_master_weighted(eligible).await
        } else {
            self.select_master_legacy(eligible).await
        }
    }

    /// `selectMasterByWeightedScore()`
    async fn select_master_weighted(&mut self, group: Vec<Channel>) -> laravel::Result<Option<Channel>> {
        let group = self.prefer_catchup(group);
        let mut scored = Vec::with_capacity(group.len());
        for channel in group {
            let score = self.score(&channel).await?;
            scored.push((channel, score));
        }
        let Some(max) = scored.iter().map(|(_, score)| *score).max() else {
            return Ok(None);
        };
        let top: Vec<Channel> = scored
            .into_iter()
            .filter(|(_, score)| *score == max)
            .map(|(channel, _)| channel)
            .collect();
        Ok(self.preferred_or_first(top))
    }

    /// The preferred playlist's channel with the lowest sort, else the lowest sort overall
    /// (`->where('playlist_id', $preferred)->sortBy('sort')->first()`).
    fn preferred_or_first(&self, channels: Vec<Channel>) -> Option<Channel> {
        if self.options.playlist_id != 0 {
            let preferred: Vec<Channel> = channels
                .iter()
                .filter(|channel| channel.playlist_id == Some(self.options.playlist_id))
                .cloned()
                .collect();
            if !preferred.is_empty() {
                return sort_by_sort_column(preferred).into_iter().next();
            }
        }
        sort_by_sort_column(channels).into_iter().next()
    }

    fn prefer_catchup(&self, group: Vec<Channel>) -> Vec<Channel> {
        if !self.options.prefer_catchup_as_primary {
            return group;
        }
        let catchup: Vec<Channel> = group.iter().filter(|channel| channel.has_catchup()).cloned().collect();
        if catchup.is_empty() { group } else { catchup }
    }

    /// `selectMasterLegacy()`
    async fn select_master_legacy(&mut self, group: Vec<Channel>) -> laravel::Result<Option<Channel>> {
        let group = self.prefer_catchup(group);
        if self.options.check_resolution {
            let mut with_resolution = Vec::with_capacity(group.len());
            for channel in group {
                let resolution = self.resolution(&channel).await?;
                with_resolution.push((channel, resolution));
            }
            let Some(max) = with_resolution.iter().map(|(_, resolution)| *resolution).max() else {
                return Ok(None);
            };
            let highest: Vec<Channel> = with_resolution
                .into_iter()
                .filter(|(_, resolution)| *resolution == max)
                .map(|(channel, _)| channel)
                .collect();
            return Ok(self.preferred_or_first(highest));
        }

        if self.options.playlist_id != 0 {
            let preferred: Vec<Channel> = group
                .iter()
                .filter(|channel| channel.playlist_id == Some(self.options.playlist_id))
                .cloned()
                .collect();
            if !preferred.is_empty() {
                return Ok(sort_by_sort_column(preferred).into_iter().next());
            }
        }

        let mut keyed: Vec<((i64, f64), Channel)> = group
            .into_iter()
            .map(|channel| ((self.playlist_rank(&channel), channel.sort_or_last()), channel))
            .collect();
        keyed.sort_by(|(a, _), (b, _)| compare_tuple(&[a.0 as f64, a.1], &[b.0 as f64, b.1]));
        Ok(keyed.into_iter().next().map(|(_, channel)| channel))
    }

    fn playlist_rank(&self, channel: &Channel) -> i64 {
        channel
            .playlist_id
            .and_then(|id| self.playlist_priority.get(&id).copied())
            .unwrap_or(999)
    }

    /// `filterFailoverCandidates()`: a failover playing the master's exact URL adds nothing.
    fn filter_failover_candidates(&self, group: Vec<Channel>, master: &Channel) -> Vec<Channel> {
        let Some(master_url) = effective_url(master) else {
            return group;
        };
        group
            .into_iter()
            .filter(|channel| effective_url(channel).as_deref() != Some(master_url.as_str()))
            .collect()
    }

    /// `sortFailoverChannelsByScore()`, a stable sort like Laravel's `sortBy()`.
    async fn sort_failovers(&mut self, channels: Vec<Channel>) -> laravel::Result<Vec<Channel>> {
        let mut keyed: Vec<(Vec<f64>, Channel)> = Vec::with_capacity(channels.len());
        for channel in channels {
            let dead = if channel.last_scrubber_live == Some(false) {
                1.0
            } else {
                0.0
            };
            let key = if self.options.weighted_config.is_some() {
                let score = self.score(&channel).await?;
                vec![dead, -(score as f64), channel.sort_or_last()]
            } else {
                let no_catchup = if self.options.prefer_catchup_as_primary && !channel.has_catchup() {
                    1.0
                } else {
                    0.0
                };
                if self.options.check_resolution {
                    let resolution = self.resolution(&channel).await?;
                    vec![
                        dead,
                        no_catchup,
                        -(resolution as f64),
                        self.playlist_rank(&channel) as f64,
                        channel.sort_or_last(),
                    ]
                } else {
                    vec![
                        dead,
                        no_catchup,
                        self.playlist_rank(&channel) as f64,
                        channel.sort_or_last(),
                    ]
                }
            };
            keyed.push((key, channel));
        }
        keyed.sort_by(|(a, _), (b, _)| compare_tuple(a, b));
        Ok(keyed.into_iter().map(|(_, channel)| channel).collect())
    }

    /// `calculateChannelScore()`
    async fn score(&mut self, channel: &Channel) -> laravel::Result<i64> {
        let order = self.priority_order.clone();
        let mut score = 0;
        let mut multiplier = order.len() as i64 * 1000;
        for attribute in order {
            let attribute_score = match attribute.as_str() {
                "playlist_priority" => (100 - self.playlist_rank(channel)).max(0),
                "group_priority" => channel
                    .group_id
                    .and_then(|group| self.group_priority.get(&group).copied())
                    .unwrap_or(0),
                "catchup_support" => {
                    if channel.has_catchup() {
                        100
                    } else {
                        0
                    }
                }
                "resolution" => (self.resolution(channel).await? / 82_944).min(100),
                "codec" => self.codec_score(channel).await?,
                "keyword_match" => self.keyword_score(channel),
                _ => 0,
            };
            score += attribute_score * multiplier;
            multiplier = (multiplier - 1000).max(1);
        }
        Ok(score)
    }

    /// `getCodecScore()`
    async fn codec_score(&mut self, channel: &Channel) -> laravel::Result<i64> {
        let preferred = self
            .options
            .weighted_config
            .as_ref()
            .and_then(|config| config.get("prefer_codec"))
            .map(json::to_string)
            .unwrap_or_default();
        if strings::falsy(&preferred) {
            return Ok(0);
        }
        let Some(codec) = self
            .video_stream(channel)
            .await?
            .and_then(|video| video.get("codec_name").map(json::to_string))
        else {
            return Ok(0);
        };
        if strings::falsy(&codec) {
            return Ok(0);
        }
        let (preferred, codec) = (preferred.to_lowercase(), codec.to_lowercase());
        let hevc = codec.contains("hevc") || codec.contains("h265") || codec.contains("265");
        let h264 = codec.contains("h264") || codec.contains("avc") || codec.contains("264");
        Ok(match preferred.as_str() {
            "hevc" | "h265" if hevc => 100,
            "h264" | "avc" if h264 => 100,
            _ => 0,
        })
    }

    /// `getKeywordScore()`
    fn keyword_score(&self, channel: &Channel) -> i64 {
        let Some(Value::Array(keywords)) = self
            .options
            .weighted_config
            .as_ref()
            .and_then(|config| config.get("priority_keywords"))
        else {
            return 0;
        };
        if keywords.is_empty() {
            return 0;
        }
        let name = channel
            .title
            .clone()
            .or_else(|| channel.name.clone())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let matches = keywords
            .iter()
            .filter(|keyword| name.contains(&json::to_string(keyword).to_ascii_lowercase()))
            .count() as i64;
        (matches * 25).min(100)
    }

    /// `getResolution()`
    async fn resolution(&mut self, channel: &Channel) -> laravel::Result<i64> {
        Ok(match self.video_stream(channel).await? {
            Some(video) => php_int(video.get("width")) * php_int(video.get("height")),
            None => 0,
        })
    }

    /// The first video stream of `ensureStreamStats()`.
    async fn video_stream(&mut self, channel: &Channel) -> laravel::Result<Option<Value>> {
        let stats = self.ensure_stream_stats(channel).await?;
        Ok(stats.as_array().and_then(|streams| {
            streams.iter().find_map(|stream| {
                let stream = stream.get("stream")?;
                (stream.get("codec_type").and_then(Value::as_str) == Some("video")).then(|| stream.clone())
            })
        }))
    }

    /// `Channel::ensureStreamStats()`: the stored stats, or an ffprobe run persisted on success.
    /// A failed probe isn't remembered, so PHP probes again on the next read; so does this.
    async fn ensure_stream_stats(&mut self, channel: &Channel) -> laravel::Result<Value> {
        let stored = self
            .probed
            .get(&channel.id)
            .cloned()
            .or_else(|| channel.stream_stats.clone());
        if let Some(stored) = stored {
            let decoded: Value = serde_json::from_str(&stored).unwrap_or(Value::Null);
            if !!json::truthy(&decoded) {
                return Ok(decoded);
            }
        }

        if !self.probe_missing {
            return Ok(Value::Null);
        }
        let url = channel.url_custom.clone().or_else(|| channel.url.clone());
        let title = channel.title.as_deref().unwrap_or("");
        let reach_private = match stream_probe::probe_reach(url.as_deref(), Some(self.options.user_id)).await {
            Ok(reach_private) => reach_private,
            Err(refused) => {
                tracing::warn!(channel_id = channel.id, "Not probing channel: {refused}");
                return Ok(serde_json::json!([]));
            }
        };
        let stats = stream_probe::probe_stream_stats(url.as_deref(), "channel", title, true, 15, reach_private).await;
        if !!json::truthy(&stats) {
            stream_probe::save_channel_stats(channel.id, &stats, &self.timezone).await?;
            self.probed.insert(channel.id, stats.to_string());
        }
        Ok(stats)
    }

    /// `processRegexMerges()`: one group per valid pattern, of every channel whose title or name
    /// matches it, read 500 at a time by id.
    async fn regex_merges(&mut self) -> laravel::Result<()> {
        let mut patterns: Vec<Value> = self.options.regex_patterns.clone().unwrap_or_default();
        if patterns.is_empty() {
            let config = models::Playlist::find(self.options.playlist_id)
                .await?
                .and_then(|playlist| playlist.auto_merge_config);
            patterns = config
                .and_then(|config| config.get("regex_patterns").cloned())
                .and_then(|patterns| patterns.as_array().cloned())
                .unwrap_or_default();
            if patterns.is_empty() {
                return Ok(());
            }
        }

        // `@preg_match($pattern, '') !== false` keeps the patterns that compile
        let compiled: Vec<Pattern> = patterns
            .iter()
            .filter_map(|pattern| Pattern::compile(&json::to_string(pattern)).ok())
            .collect();
        if compiled.is_empty() {
            return Ok(());
        }

        let mut matches: Vec<Vec<Channel>> = vec![Vec::new(); compiled.len()];
        // `->orderBy('id')->chunk(500)`: pages by offset, as PHP's chunk() does
        let query = self
            .optional_filters(self.channels(), false, &[], true)
            .order_by(models::Channel::id);
        let mut pages = query.chunk(500);
        while let Some(page) = pages.try_next().await? {
            for model in page {
                let channel = Channel::from_model(model, false, false);
                let title = first_filled(&channel.title_custom, &channel.title);
                let name = first_filled(&channel.name_custom, &channel.name);
                for (index, pattern) in compiled.iter().enumerate() {
                    if pattern.is_match(&title) || pattern.is_match(&name) {
                        matches[index].push(channel.clone());
                    }
                }
            }
        }

        for group in matches {
            if group.len() <= 1 {
                continue;
            }
            self.link_group(group, true).await?;
        }
        Ok(())
    }
}

/// `$a ?: $b`, as a string (`null` and falsy values fall through).
fn first_filled(primary: &Option<String>, fallback: &Option<String>) -> String {
    primary
        .as_deref()
        .filter(|value| !strings::falsy(value))
        .or(fallback.as_deref())
        .unwrap_or("")
        .to_string()
}

/// `resolveEffectiveUrl()`
fn effective_url(channel: &Channel) -> Option<String> {
    let url = first_filled(&channel.url_custom, &channel.url);
    let url = url.trim().to_string();
    (!url.is_empty()).then_some(url)
}

/// `$collection->sortBy('sort')`: nulls first, then numerically; stable.
fn sort_by_sort_column(mut channels: Vec<Channel>) -> Vec<Channel> {
    channels.sort_by(|a, b| match (a.sort, b.sort) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    });
    channels
}

/// PHP's `<=>` on two same-length arrays of numbers.
fn compare_tuple(a: &[f64], b: &[f64]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        match x.partial_cmp(y) {
            Some(Ordering::Equal) | None => continue,
            Some(order) => return order,
        }
    }
    Ordering::Equal
}

fn php_int(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(string)) => numbers::int(string),
        Some(Value::Bool(bool)) => i64::from(*bool),
        _ => 0,
    }
}

/// `ChannelMergeKeyService::fallbackKeyFor()`: a normalized name (or its alias group) for
/// channels without a usable stream id.
struct FallbackMatcher {
    alias_rules: bool,
    normalized_names: bool,
    aliases: HashMap<String, String>,
}

static NOT_LETTER_OR_NUMBER: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::compile("/[^\\pL\\pN]+/u").expect("valid pattern"));

/// `normalizeName()`: lowercase, letters and numbers only.
fn normalize_name(name: Option<&str>) -> Option<String> {
    let lowered = strings::trim(name.unwrap_or("")).to_lowercase();
    let normalized = NOT_LETTER_OR_NUMBER.replace_all(&lowered, "").unwrap_or_default();
    (!normalized.is_empty()).then_some(normalized)
}

impl FallbackMatcher {
    fn new(config: &Value) -> Self {
        let mode = config.get("mode").and_then(Value::as_str).unwrap_or("normalized_name");
        let mode = if matches!(
            mode,
            "normalized_name" | "alias_rules" | "normalized_name_and_alias_rules"
        ) {
            mode
        } else {
            "normalized_name"
        };
        let alias_rules = matches!(mode, "alias_rules" | "normalized_name_and_alias_rules");
        Self {
            alias_rules,
            normalized_names: matches!(mode, "normalized_name" | "normalized_name_and_alias_rules"),
            aliases: if alias_rules {
                build_alias_map(config.get("alias_rules"))
            } else {
                HashMap::new()
            },
        }
    }

    fn key_for(&self, channel: &Channel) -> Option<String> {
        let stream_id = first_filled(&channel.stream_id_custom, &channel.stream_id);
        if !strings::trim(&stream_id).is_empty() {
            return None;
        }

        let mut names: Vec<String> = Vec::new();
        for name in [
            &channel.title_custom,
            &channel.title,
            &channel.name_custom,
            &channel.name,
        ] {
            if let Some(normalized) = normalize_name(name.as_deref())
                && !names.contains(&normalized)
            {
                names.push(normalized);
            }
        }

        if self.alias_rules {
            for name in &names {
                if let Some(group) = self.aliases.get(name) {
                    return Some(format!("alias:{group}"));
                }
            }
        }
        if self.normalized_names {
            return names.into_iter().next();
        }
        None
    }
}

/// `buildAliasMap()`: alias => group label, dropping aliases claimed by more than one group.
fn build_alias_map(rules: Option<&Value>) -> HashMap<String, String> {
    let mut groups_by_alias: Vec<(String, Vec<String>)> = Vec::new();
    let Some(Value::Array(rules)) = rules else {
        return HashMap::new();
    };
    for (index, rule) in rules.iter().enumerate() {
        let Value::Object(rule) = rule else { continue };
        let label_value = rule.get("label").filter(|label| !label.is_null());
        let label =
            normalize_name(label_value.map(json::to_string).as_deref()).unwrap_or_else(|| format!("group{index}"));
        let mut aliases: Vec<Option<String>> = match rule.get("aliases") {
            Some(Value::String(aliases)) => aliases
                .split(['\n', ','])
                .flat_map(|part| part.split('\r'))
                .map(|alias| Some(alias.to_string()))
                .collect(),
            Some(Value::Array(aliases)) => aliases
                .iter()
                .map(|alias| match alias {
                    Value::String(_) | Value::Number(_) | Value::Bool(_) => Some(json::to_string(alias)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        aliases.push(label_value.map(json::to_string));

        for alias in aliases {
            let Some(alias) = normalize_name(alias.as_deref()) else {
                continue;
            };
            match groups_by_alias.iter_mut().find(|(existing, _)| *existing == alias) {
                Some((_, labels)) => {
                    if !labels.contains(&label) {
                        labels.push(label.clone());
                    }
                }
                None => groups_by_alias.push((alias, vec![label.clone()])),
            }
        }
    }
    groups_by_alias
        .into_iter()
        .filter(|(_, labels)| labels.len() == 1)
        .map(|(alias, mut labels)| (alias, labels.remove(0)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn auto_merge(config: &Value) -> AutoMerge<'_> {
        AutoMerge {
            playlist_id: 7,
            user_id: 1,
            config,
            deactivate_failover: false,
        }
    }

    #[test]
    fn resolves_auto_merge_sources_like_sync_listener() {
        let config = json!({
            "preferred_playlist_id": "9",
            "failover_playlists": [{"playlist_failover_id": 8}, "9", 7, {"playlist_failover_id": null}, 0, "7"],
        });
        let (playlists, preferred) = auto_merge(&config).sources();
        assert_eq!(
            playlists,
            vec![
                json!({"playlist_failover_id": 7}),
                json!({"playlist_failover_id": 8}),
                json!({"playlist_failover_id": "9"}),
            ]
        );
        assert_eq!(preferred, 9);
        let series = auto_merge(&json!({"merge_series": "1", "failover_playlists": [8, 8]}))
            .series_merge()
            .unwrap();
        assert_eq!(series.playlist_ids, vec![7, 8]);
        assert!(auto_merge(&json!([])).series_merge().is_none());
    }

    #[test]
    fn builds_auto_merge_jobs_like_get_merge_job() {
        let config = json!({"merge_key": "tmdb_id", "exclude_disabled_groups": "0", "regex_patterns": []});
        let live = auto_merge(&config).channel_merge("live");
        assert_eq!(live.merge_key, "stream_id");
        assert_eq!(live.new_channels_only, Some(true));
        assert!(
            live.weighted_config.is_none() && live.regex_patterns.is_none() && live.fallback_merge_config.is_none()
        );
        assert_eq!(auto_merge(&config).channel_merge("vod").merge_key, "tmdb_id");
        let weighted = auto_merge(&json!({"prefer_codec": "hevc"})).channel_merge("live");
        assert_eq!(
            weighted.weighted_config,
            Some(json!({
                "priority_attributes": null,
                "group_priorities": [],
                "priority_keywords": [],
                "prefer_codec": "hevc",
                "exclude_disabled_groups": false,
            }))
        );
    }

    #[test]
    fn normalizes_names_like_the_merge_key_service() {
        assert_eq!(normalize_name(Some("  CNN HD ")).as_deref(), Some("cnnhd"));
        assert_eq!(normalize_name(Some("Ünïcödé-1")).as_deref(), Some("ünïcödé1"));
        assert_eq!(normalize_name(Some(" - ")), None);
        assert_eq!(normalize_name(None), None);
    }

    #[test]
    fn maps_aliases_and_drops_ambiguous_ones() {
        let map = build_alias_map(Some(&json!([
            {"label": "BBC One", "aliases": "BBC 1, BBC1 HD\nbbc one"},
            {"label": "ITV", "aliases": ["ITV 1", "BBC 1"]},
        ])));
        assert_eq!(map.get("bbc1hd").map(String::as_str), Some("bbcone"));
        assert_eq!(map.get("bbcone").map(String::as_str), Some("bbcone"));
        assert_eq!(map.get("itv1").map(String::as_str), Some("itv"));
        assert!(!map.contains_key("bbc1"));
    }

    #[test]
    fn compares_tuples_like_php() {
        assert_eq!(compare_tuple(&[0.0, -5.0, 3.0], &[0.0, -5.0, 4.0]), Ordering::Less);
        assert_eq!(compare_tuple(&[1.0, 0.0], &[0.0, 9.0]), Ordering::Greater);
    }
}
