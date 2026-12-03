//! `App\Jobs\MergeChannels`: link channels that carry the same stream (by stream id or TMDB
//! id, by normalized name, or by the playlist's regex patterns) as failovers of one master
//! channel, chosen by playlist priority, resolution and the weighted scoring options.
//!
//! The editor builds the job (`SyncListener::getMergeJob()`) and sends its properties; this
//! runs `handle()` and returns the counts for the editor's notification.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::php;
use crate::playlist_import::sql;
use crate::playlist_import::xtream::wall_clock;
use crate::preg::Pattern;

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

fn default_content_type() -> String {
    "live".into()
}

fn default_merge_key() -> String {
    "stream_id".into()
}

#[derive(Debug, Default, Serialize)]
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
    fn from_row(row: &sqlx::postgres::PgRow, with_stats: bool, with_tmdb: bool) -> Self {
        let text = |column: &str| row.try_get::<Option<String>, _>(column).ok().flatten();
        let tmdb_key = if with_tmdb { tmdb_id(row) } else { None };
        Channel {
            id: row.get("id"),
            playlist_id: row.get("playlist_id"),
            group_id: row.get("group_id"),
            title: text("title"),
            title_custom: text("title_custom"),
            name: text("name"),
            name_custom: text("name_custom"),
            stream_id: text("stream_id"),
            stream_id_custom: text("stream_id_custom"),
            url: text("url"),
            url_custom: text("url_custom"),
            sort: text("sort_text").and_then(|sort| sort.parse().ok()),
            catchup: text("catchup"),
            enabled: row.get::<Option<bool>, _>("enabled").unwrap_or(false),
            last_scrubber_live: row.get("last_scrubber_live"),
            stream_stats: if with_stats { text("stream_stats_text") } else { None },
            tmdb_key,
        }
    }

    /// `$channel->sort ?? 999999`
    fn sort_or_last(&self) -> f64 {
        self.sort.unwrap_or(999_999.0)
    }

    fn has_catchup(&self) -> bool {
        self.catchup.as_deref().is_some_and(|catchup| !php::falsy(catchup))
    }
}

/// `Channel::getTmdbId()`: the column (cast to int, so a non-numeric value is 0), else the
/// TMDB ids in `info` or `movie_data`.
fn tmdb_id(row: &sqlx::postgres::PgRow) -> Option<i64> {
    let column: Option<String> = row.try_get("tmdb_id").ok().flatten();
    if let Some(column) = column {
        return Some(php::int(&column));
    }
    let json = |column: &str| -> Option<Value> { row.try_get::<Option<Value>, _>(column).ok().flatten() };
    let (info, movie) = (json("info"), json("movie_data"));
    [
        info.as_ref().and_then(|info| info.get("tmdb_id")),
        info.as_ref().and_then(|info| info.get("tmdb")),
        movie.as_ref().and_then(|movie| movie.get("tmdb_id")),
        movie.as_ref().and_then(|movie| movie.get("tmdb")),
    ]
    .into_iter()
    .flatten()
    .find(|value| !value.is_null())
    .map(|value| match value {
        Value::Number(number) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::Bool(bool) => i64::from(*bool),
        other => php::int(&php::to_string(other)),
    })
}

struct Merge<'a> {
    options: &'a Options,
    pool: PgPool,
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
    counts: Counts,
}

pub async fn merge(options: &Options, timezone: &TimeZone) -> laravel::Result<Counts> {
    let pool = sql::pool().await?;

    // Unified playlist ids, the preferred playlist first
    let mut ids: Vec<i64> = options
        .playlists
        .iter()
        .map(|item| match item {
            Value::Object(map) => map.get("playlist_failover_id").cloned().unwrap_or(Value::Null),
            other => other.clone(),
        })
        .map(|id| php::int(&php::to_string(&id)))
        .collect();
    if options.playlist_id != 0 {
        ids.insert(0, options.playlist_id);
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
    let playlist_priority = ids.iter().enumerate().map(|(index, id)| (*id, index as i64)).collect();

    let mut merge = Merge {
        options,
        pool,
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
    };
    merge.run().await?;
    Ok(merge.counts)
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
        let attribute = php::trim(attribute);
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

        // Pass 1: the stream id (or TMDB id) merge key
        let tmdb = self.uses_tmdb();
        let mut conditions = self.base_conditions();
        if !tmdb {
            conditions.push_str(" and (\"stream_id_custom\" != '' or \"stream_id\" != '')");
        }
        conditions.push_str(&self.optional_conditions(exclude_existing, &existing_failover_ids, true));
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select *, \"sort\"::text as \"sort_text\", \"stream_stats\"::text as \"stream_stats_text\" from \"channels\" where {conditions}"
        )))
            .fetch_all(&self.pool)
            .await?;
        let mut groups: Vec<(String, Vec<Channel>)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for row in &rows {
            let channel = Channel::from_row(row, true, tmdb);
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
            .filter(|config| truthy(&config["enabled"]))
        {
            let mut conditions = self.base_conditions();
            conditions.push_str(
                " and (\"stream_id_custom\" is null or \"stream_id_custom\" = '') and (\"stream_id\" is null or \"stream_id\" = '')",
            );
            conditions.push_str(&self.optional_conditions(exclude_existing, &existing_failover_ids, true));
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "select \"id\", \"user_id\", \"playlist_id\", \"group_id\", \"title\", \"title_custom\", \"name\", \"name_custom\", \
                 \"stream_id\", \"stream_id_custom\", \"url\", \"url_custom\", \"sort\"::text as \"sort_text\", \"catchup\", \"enabled\", \
                 \"stream_stats\"::text as \"stream_stats_text\", \"last_scrubber_live\" from \"channels\" where {conditions}"
            )))
            .fetch_all(&self.pool)
            .await?;
            let matcher = FallbackMatcher::new(config);
            let mut groups: Vec<(String, Vec<Channel>)> = Vec::new();
            let mut index: HashMap<String, usize> = HashMap::new();
            for row in &rows {
                let channel = Channel::from_row(row, true, false);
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
        Ok(())
    }

    fn uses_tmdb(&self) -> bool {
        self.options.content_type == "vod" && self.options.merge_key == "tmdb_id"
    }

    /// `Channel::where('user_id')->eligibleForMerge()->whereIn('playlist_id')` plus the
    /// content type scope and the global scope excluding AIOStreams failover clones.
    fn base_conditions(&self) -> String {
        let ids: Vec<String> = self.playlist_ids.iter().map(i64::to_string).collect();
        let ids = if ids.is_empty() {
            "null".to_string()
        } else {
            ids.join(", ")
        };
        let content = if self.options.content_type == "vod" {
            "\"is_vod\" = true"
        } else {
            "(\"is_vod\" = false or \"is_vod\" is null)"
        };
        format!(
            "\"user_id\" = {} and \"aio_integration_id\" is null and \"can_merge\" = true and \"playlist_id\" in ({ids}) and {content} \
             and \"channels\".\"is_aio_failover_clone\" = false",
            self.options.user_id
        )
    }

    fn optional_conditions(&self, exclude_existing: bool, existing: &[i64], new_only: bool) -> String {
        let mut conditions = String::new();
        if let Some(group_id) = self.options.group_id.filter(|id| *id != 0) {
            conditions.push_str(&format!(" and \"group_id\" = {group_id}"));
        }
        if exclude_existing {
            let ids: Vec<String> = existing.iter().map(i64::to_string).collect();
            conditions.push_str(&format!(" and \"id\" not in ({})", ids.join(", ")));
        }
        if new_only && self.options.new_channels_only == Some(true) {
            conditions.push_str(" and \"new\" = true");
        }
        conditions
    }

    /// `getChannelMergeKey()`
    fn merge_key(&self, channel: &Channel) -> Option<String> {
        if self.uses_tmdb() {
            return channel.tmdb_key.filter(|id| *id != 0).map(|id| format!("tmdb:{id}"));
        }
        let stream_id = channel
            .stream_id_custom
            .as_deref()
            .filter(|value| !php::falsy(value))
            .or(channel.stream_id.as_deref())
            .unwrap_or("");
        let stream_id = php::trim(stream_id);
        (!stream_id.is_empty()).then(|| format!("stream:{}", stream_id.to_ascii_lowercase()))
    }

    /// `initializeCaches()`
    async fn initialize_caches(&mut self) -> Result<(), sqlx::Error> {
        if let Some(Value::Array(priorities)) = self
            .options
            .weighted_config
            .as_ref()
            .and_then(|config| config.get("group_priorities"))
        {
            for priority in priorities {
                let group = php::int(&php::to_string(&priority["group_id"]));
                let weight = php::int(&php::to_string(&priority["weight"]));
                self.group_priority.insert(group, weight);
            }
        }
        let exclude = self
            .options
            .weighted_config
            .as_ref()
            .is_some_and(|config| truthy(&config["exclude_disabled_groups"]));
        if exclude && !self.playlist_ids.is_empty() {
            self.disabled_group_ids = sqlx::query_scalar(
                "select \"id\" from \"groups\" where \"playlist_id\" = any($1) and \"enabled\" = false and \"groups\".\"deleted_at\" is null",
            )
            .bind(&self.playlist_ids)
            .fetch_all(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// `mergeOwnedFailoversQuery()`: links whose master and failover both belong to the merge.
    fn owned_condition(&self) -> String {
        let ids: Vec<String> = self.playlist_ids.iter().map(i64::to_string).collect();
        let ids = if ids.is_empty() {
            "null".to_string()
        } else {
            ids.join(", ")
        };
        format!(
            "\"channel_failovers\".\"user_id\" = {user} \
             and exists (select * from \"channels\" where \"channel_failovers\".\"channel_id\" = \"channels\".\"id\" and \"playlist_id\" in ({ids}) and \"channels\".\"is_aio_failover_clone\" = false) \
             and exists (select * from \"channels\" where \"channel_failovers\".\"channel_failover_id\" = \"channels\".\"id\" and \"playlist_id\" in ({ids}) and \"channels\".\"is_aio_failover_clone\" = false)",
            user = self.options.user_id
        )
    }

    async fn owned_failovers(&self) -> Result<Vec<(i64, i64)>, sqlx::Error> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"channel_id\", \"channel_failover_id\" from \"channel_failovers\" where {}",
            self.owned_condition()
        )))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|row| {
                (
                    row.get::<i64, _>("channel_id"),
                    row.get::<i64, _>("channel_failover_id"),
                )
            })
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
            return Ok(());
        };
        self.prepare_master(&master).await?;

        let mut sort_order: i64 = if continue_sort {
            let max: Option<i64> =
                sqlx::query_scalar("select max(\"sort\")::bigint from \"channel_failovers\" where \"channel_id\" = $1")
                    .bind(master.id)
                    .fetch_one(&self.pool)
                    .await?;
            max.unwrap_or(0) + 1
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
            self.link(master.id, failover.id, sort_order).await?;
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
    async fn set_enabled(&mut self, id: i64, enabled: bool) -> Result<(), sqlx::Error> {
        sqlx::query("update \"channels\" set \"enabled\" = $1, \"updated_at\" = $2::timestamp where \"id\" = $3")
            .bind(enabled)
            .bind(wall_clock(Timestamp::now(), &self.timezone))
            .bind(id)
            .execute(&self.pool)
            .await?;
        self.enabled.insert(id, enabled);
        self.counts.enabled_changed = true;
        Ok(())
    }

    /// `ChannelFailover::updateOrCreate()`
    async fn link(&self, master: i64, failover: i64, sort: i64) -> Result<(), sqlx::Error> {
        let now = wall_clock(Timestamp::now(), &self.timezone);
        let existing = sqlx::query(
            "select \"id\", \"user_id\", \"sort\" from \"channel_failovers\" where (\"channel_id\" = $1 and \"channel_failover_id\" = $2) limit 1",
        )
        .bind(master)
        .bind(failover)
        .fetch_optional(&self.pool)
        .await?;
        match existing {
            Some(row) => {
                let unchanged = row.get::<Option<i64>, _>("user_id") == Some(self.options.user_id)
                    && row.get::<Option<i32>, _>("sort").map(i64::from) == Some(sort);
                if !unchanged {
                    sqlx::query("update \"channel_failovers\" set \"user_id\" = $1, \"sort\" = $2, \"updated_at\" = $3::timestamp where \"id\" = $4")
                        .bind(self.options.user_id)
                        .bind(sort as i32)
                        .bind(&now)
                        .bind(row.get::<i64, _>("id"))
                        .execute(&self.pool)
                        .await?;
                }
            }
            None => {
                sqlx::query(
                    "insert into \"channel_failovers\" (\"channel_id\", \"channel_failover_id\", \"user_id\", \"sort\", \"updated_at\", \"created_at\") \
                     values ($1, $2, $3, $4, $5::timestamp, $5::timestamp)",
                )
                .bind(master)
                .bind(failover)
                .bind(self.options.user_id)
                .bind(sort as i32)
                .bind(&now)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// `prepareSelectedMaster()`: the master stops being anyone's failover in this merge, and
    /// is enabled when it may be.
    async fn prepare_master(&mut self, master: &Channel) -> laravel::Result<()> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from \"channel_failovers\" where {} and \"channel_failover_id\" = $1",
            self.owned_condition()
        )))
        .bind(master.id)
        .execute(&self.pool)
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
            .map(php::to_string)
            .unwrap_or_default();
        if php::falsy(&preferred) {
            return Ok(0);
        }
        let Some(codec) = self
            .video_stream(channel)
            .await?
            .and_then(|video| video.get("codec_name").map(php::to_string))
        else {
            return Ok(0);
        };
        if php::falsy(&codec) {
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
            .filter(|keyword| name.contains(&php::to_string(keyword).to_ascii_lowercase()))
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
            if !php_empty(&decoded) {
                return Ok(decoded);
            }
        }

        let stats = probe_stream_stats(channel).await;
        if !php_empty(&stats) {
            let encoded = stats.to_string();
            sqlx::query("update \"channels\" set \"stream_stats\" = $1::jsonb, \"stream_stats_probed_at\" = $2::timestamp where \"id\" = $3")
                .bind(&encoded)
                .bind(wall_clock(Timestamp::now(), &self.timezone))
                .bind(channel.id)
                .execute(&self.pool)
                .await?;
            self.probed.insert(channel.id, encoded);
        }
        Ok(stats)
    }

    /// `processRegexMerges()`: one group per valid pattern, of every channel whose title or name
    /// matches it, read 500 at a time by id.
    async fn regex_merges(&mut self) -> laravel::Result<()> {
        let mut patterns: Vec<Value> = self.options.regex_patterns.clone().unwrap_or_default();
        if patterns.is_empty() {
            let config: Option<Value> =
                sqlx::query_scalar("select \"auto_merge_config\"::jsonb from \"playlists\" where \"id\" = $1")
                    .bind(self.options.playlist_id)
                    .fetch_optional(&self.pool)
                    .await?
                    .flatten();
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
            .filter_map(|pattern| Pattern::compile(&php::to_string(pattern)).ok())
            .collect();
        if compiled.is_empty() {
            return Ok(());
        }

        let mut matches: Vec<Vec<Channel>> = vec![Vec::new(); compiled.len()];
        let mut conditions = self.base_conditions();
        conditions.push_str(&self.optional_conditions(false, &[], true));
        let mut offset = 0;
        loop {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "select \"id\", \"user_id\", \"playlist_id\", \"group_id\", \"title\", \"title_custom\", \"name\", \"name_custom\", \
                 \"stream_id\", \"stream_id_custom\", \"url\", \"url_custom\", \"sort\"::text as \"sort_text\", \"catchup\", \"enabled\", \
                 \"last_scrubber_live\" from \"channels\" where {conditions} order by \"channels\".\"id\" asc limit 500 offset {offset}"
            )))
            .fetch_all(&self.pool)
            .await?;
            if rows.is_empty() {
                break;
            }
            for row in &rows {
                let channel = Channel::from_row(row, false, false);
                let title = first_filled(&channel.title_custom, &channel.title);
                let name = first_filled(&channel.name_custom, &channel.name);
                for (index, pattern) in compiled.iter().enumerate() {
                    if pattern.is_match(&title) || pattern.is_match(&name) {
                        matches[index].push(channel.clone());
                    }
                }
            }
            if rows.len() < 500 {
                break;
            }
            offset += 500;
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
        .filter(|value| !php::falsy(value))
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

fn truthy(value: &Value) -> bool {
    !php_empty(value)
}

/// PHP's `empty()` of a decoded value.
fn php_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(bool) => !bool,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(string) => php::falsy(string),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

fn php_int(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(string)) => php::int(string),
        Some(Value::Bool(bool)) => i64::from(*bool),
        _ => 0,
    }
}

/// `Channel::probeStreamStats()`: ffprobe's streams (and container format), or `[]` when it
/// can't run or fails.
async fn probe_stream_stats(channel: &Channel) -> Value {
    let url = channel
        .url_custom
        .clone()
        .or_else(|| channel.url.clone())
        .unwrap_or_default();
    if php::falsy(&url) {
        return json!([]);
    }

    let child = tokio::process::Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
            &url,
        ])
        .kill_on_drop(true)
        .output();
    let output = match tokio::time::timeout(Duration::from_secs(15), child).await {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(output)) => {
            tracing::warn!(
                "Error running ffprobe for channel \"{}\": {}",
                channel.title.as_deref().unwrap_or(""),
                String::from_utf8_lossy(&output.stderr)
            );
            return json!([]);
        }
        Ok(Err(error)) => {
            tracing::warn!(
                "Error running ffprobe for channel \"{}\": {error}",
                channel.title.as_deref().unwrap_or("")
            );
            return json!([]);
        }
        Err(_) => {
            tracing::warn!(
                "Error running ffprobe for channel \"{}\": timed out",
                channel.title.as_deref().unwrap_or("")
            );
            return json!([]);
        }
    };

    let json: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let Some(streams) = json.get("streams").and_then(Value::as_array) else {
        return json!([]);
    };
    let field = |stream: &Value, name: &str| stream.get(name).cloned().unwrap_or(Value::Null);
    let mut stats: Vec<Value> = streams
        .iter()
        .filter(|stream| stream.get("codec_name").is_some_and(|name| !name.is_null()))
        .map(|stream| {
            json!({"stream": {
                "codec_type": field(stream, "codec_type"),
                "codec_name": field(stream, "codec_name"),
                "codec_long_name": field(stream, "codec_long_name"),
                "profile": field(stream, "profile"),
                "level": field(stream, "level"),
                "width": field(stream, "width"),
                "height": field(stream, "height"),
                "bit_rate": field(stream, "bit_rate"),
                "avg_frame_rate": field(stream, "avg_frame_rate"),
                "display_aspect_ratio": field(stream, "display_aspect_ratio"),
                "sample_rate": field(stream, "sample_rate"),
                "channels": field(stream, "channels"),
                "channel_layout": field(stream, "channel_layout"),
                "bits_per_raw_sample": field(stream, "bits_per_raw_sample"),
                "refs": field(stream, "refs"),
                "pix_fmt": field(stream, "pix_fmt"),
                "color_transfer": field(stream, "color_transfer"),
                "color_space": field(stream, "color_space"),
                "color_primaries": field(stream, "color_primaries"),
                "color_range": field(stream, "color_range"),
                "codec_tag_string": field(stream, "codec_tag_string"),
                "side_data_list": field(stream, "side_data_list"),
                "tags": stream.get("tags").cloned().unwrap_or_else(|| json!([])),
            }})
        })
        .collect();
    let format = json.get("format");
    let format_name = format
        .and_then(|format| format.get("format_name"))
        .cloned()
        .unwrap_or(Value::Null);
    let bit_rate = format
        .and_then(|format| format.get("bit_rate"))
        .cloned()
        .unwrap_or(Value::Null);
    if !format_name.is_null() || !bit_rate.is_null() {
        stats.push(json!({"format": {"format_name": format_name, "bit_rate": bit_rate}}));
    }
    Value::Array(stats)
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
    let lowered = php::trim(name.unwrap_or("")).to_lowercase();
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
        if !php::trim(&stream_id).is_empty() {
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
            normalize_name(label_value.map(php::to_string).as_deref()).unwrap_or_else(|| format!("group{index}"));
        let mut aliases: Vec<Option<String>> = match rule.get("aliases") {
            Some(Value::String(aliases)) => aliases
                .split(['\n', ','])
                .flat_map(|part| part.split('\r'))
                .map(|alias| Some(alias.to_string()))
                .collect(),
            Some(Value::Array(aliases)) => aliases
                .iter()
                .map(|alias| match alias {
                    Value::String(_) | Value::Number(_) | Value::Bool(_) => Some(php::to_string(alias)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        aliases.push(label_value.map(php::to_string));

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
