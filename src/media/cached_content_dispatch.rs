//! A dynamic group's auto-cache (`CachedContentDispatchService::dispatchForDynamicGroup()`,
//! with the automatic half of `dispatch()` and `requeue()`, and of `CachedContentArrService`):
//! each enabled member, or the latest season of each series member, queued top-ranked first.
//! Playback prefetch (`prefetchUpcomingEpisodes()`) queues the next episodes the same way.
//!
//! Members already on the user's media server are skipped (local media wins), and a copy the
//! group cached before the match appeared is marked dropped so retention releases it. New
//! titles go to the owner's caching Radarr or Sonarr instead of the provider when the playlist
//! prefers media server sources. A Never expire rule keeps its files, and its movies out of
//! Radarr cleanup, like Cache Now.
//!
//! Cache Now (`dispatch()` without `$automatic`, `dispatchMany()` and `dispatchManySeries()`)
//! queues a user's picks the same way: their rows are manual (kept until deleted), a Failed
//! one is retried, a title waiting on an Arr goes to the provider now, and a series goes to
//! Sonarr whole, with only the picked seasons monitored.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use laravel::db::{self, Values, col};
use laravel::model::{create, model, update};
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::jobs::DownloadCachedContentFile;
use crate::media::arr::{Arr, EpisodeStatus};
use crate::media::arr_failback;
use crate::media::cached_content_attempt::Attempt;
use crate::media::dynamic_groups;
use crate::models::{ArrIntegration, CachedContentFile, Episode, Series};
use crate::proxy::cached::{self, Item};
use crate::proxy::media_source;
use crate::proxy::source::{StreamChannel, StreamEpisode};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php, php_url, storage, strings};

/// `CacheDispatchResult`: what queuing one item came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatched {
    Queued,
    AlreadyCached,
    AlreadyQueued,
    Unavailable,
    Disabled,
    SentToArr,
    InArrLibrary,
}

impl Dispatched {
    pub const ALL: [Self; 7] = [
        Self::Queued,
        Self::AlreadyCached,
        Self::AlreadyQueued,
        Self::Unavailable,
        Self::Disabled,
        Self::SentToArr,
        Self::InArrLibrary,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::AlreadyCached => "already_cached",
            Self::AlreadyQueued => "already_queued",
            Self::Unavailable => "unavailable",
            Self::Disabled => "disabled",
            Self::SentToArr => "sent_to_arr",
            Self::InArrLibrary => "in_arr_library",
        }
    }
}

/// How many items ended up in each result (`emptyCounts()` and its tallies).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts([i64; 7]);

impl Counts {
    pub fn get(&self, result: Dispatched) -> i64 {
        self.0[result as usize]
    }

    fn add(&mut self, result: Dispatched) {
        self.0[result as usize] += 1;
    }

    /// Keyed by result, as the editor logs them.
    pub fn to_json(&self) -> Value {
        Value::Object(
            Dispatched::ALL
                .iter()
                .map(|result| (result.as_str().to_owned(), json!(self.get(*result))))
                .collect(),
        )
    }
}

/// `CachedContentManagedBy`.
pub(crate) const MANAGED_BY_GROUP: &str = "dynamic_group";
pub(crate) const MANAGED_BY_PREFETCH: &str = "playback_prefetch";

#[model(table = "dynamic_groups")]
pub(crate) struct Group {
    pub(crate) id: i64,
    pub(crate) playlist_id: i64,
    #[column("type")]
    pub(crate) kind: String,
    source: String,
    name: String,
}

/// The run's playlist (the group's, or the played episode's), with the columns it reads.
#[model(table = "playlists")]
struct GroupPlaylist {
    id: i64,
    user_id: i64,
    prefer_media_server_sources: bool,
    cache_prefetch_episodes: i16,
}

/// `ArrCacheMovie`: a movie auto-cache added to a Radarr with cleanup on.
#[model(table = "arr_cache_movies")]
pub(crate) struct ArrCacheMovie {
    pub(crate) id: i64,
    pub(crate) arr_integration_id: i64,
    pub(crate) tmdb_id: i32,
    pub(crate) arr_movie_id: i32,
    pub(crate) left_at: Option<laravel::time::Timestamp>,
    created_at: Option<laravel::time::Timestamp>,
    updated_at: Option<laravel::time::Timestamp>,
}

/// `cacheSettings()`: the group's rule (the first matching its identity), when it's still there.
pub(crate) struct CacheSettings {
    pub(crate) enabled: bool,
    pub(crate) never_expire: bool,
    /// Days a file that left the group's scope is kept.
    pub(crate) keep_days: i64,
    pub(crate) max_items: Option<u64>,
}

impl CacheSettings {
    pub(crate) async fn of(group: &Group) -> laravel::Result<Option<Self>> {
        let identity = (
            group.kind.clone(),
            group.source.clone(),
            strings::trim(&group.name).to_owned(),
        );
        let rules = dynamic_groups::config_rules(group.playlist_id).await?;
        let Some((_, rule)) = rules
            .into_iter()
            .find(|(_, rule)| dynamic_groups::identity(rule) == identity)
        else {
            return Ok(None);
        };
        let flag = |key: &str| rule.get(key).is_some_and(php::truthy);
        let max_items = rule.get("cache_max_items").map_or(0, php::int);
        Ok(Some(Self {
            enabled: flag("enabled") && flag("cache_enabled"),
            never_expire: flag("cache_never_expire"),
            keep_days: rule.get("cache_keep_days").map_or(0, php::int).max(0),
            max_items: u64::try_from(max_items).ok().filter(|max| *max > 0),
        }))
    }
}

/// `canCache()` past the movie check: on a playlist, with a source that isn't an HLS manifest.
fn source_cacheable(playlist_id: Option<i64>, url: &str) -> bool {
    if playlist_id.is_none() || url.is_empty() {
        return false;
    }
    !php_url::path(url).unwrap_or_default().to_lowercase().ends_with(".m3u8")
}

/// `canCache()` for a channel's columns: a VOD, on a playlist, whose source (the custom URL
/// first) isn't an HLS manifest. Cache Now shows only where it holds.
pub fn can_cache_channel(is_vod: bool, playlist_id: Option<i64>, url_custom: Option<&str>, url: Option<&str>) -> bool {
    let source = url_custom
        .filter(|url| !url.is_empty() && *url != "0")
        .or(url)
        .unwrap_or_default();
    is_vod && source_cacheable(playlist_id, source)
}

/// `canCache()` for an episode's columns: on a playlist, with a source that isn't an HLS
/// manifest.
pub fn can_cache_episode(playlist_id: i64, url: Option<&str>) -> bool {
    source_cacheable(Some(playlist_id).filter(|id| *id != 0), url.unwrap_or_default())
}

/// `requeue()` for the Cached Downloads' Retry: while caching is on and the row's movie or
/// episode can still be cached, its file removed, the row back to Pending and queued again.
pub async fn retry(file: &CachedContentFile, timezone: &TimeZone) -> laravel::Result<bool> {
    if !cached::is_enabled(&GeneralSettings::load().await?) {
        return Ok(false);
    }
    let cacheable = match file.cacheable_type.as_str() {
        "App\\Models\\Channel" => StreamChannel::find(file.cacheable_id, false)
            .await?
            .is_some_and(|channel| Member::Channel(&channel).can_cache()),
        "App\\Models\\Episode" => StreamEpisode::find(file.cacheable_id).await?.is_some_and(|episode| {
            source_cacheable(
                Some(episode.row.playlist_id).filter(|id| *id != 0),
                &episode.row.url.clone().unwrap_or_default(),
            )
        }),
        _ => false,
    };
    if !cacheable {
        return Ok(false);
    }
    reset_and_queue(file, Some(app_time::to_second(app_time::now(timezone)))).await?;
    Ok(true)
}

/// `requeue()`'s reset: whatever is left of the file deleted (`deleteStoredFile()`), the row
/// back to Pending, and its download queued.
async fn reset_and_queue(file: &CachedContentFile, now: Option<laravel::time::Timestamp>) -> laravel::Result<()> {
    if let Some(path) = file
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty() && *path != "0")
        && let Some(root) = storage::disk_root(file.disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache"))
    {
        let _ = std::fs::remove_file(root.join(path));
    }
    update!(CachedContentFile::query().filter(CachedContentFile::id.eq(file.id)) {
        status: "pending".to_owned(),
        file_path: None,
        file_size_bytes: None,
        failure_count: 0,
        last_failed_at: None,
        last_error_message: None,
        bytes_downloaded: None,
        bytes_expected: None,
        bytes_per_second: None,
        last_progress_at: None,
        updated_at: now,
    })
    .await?;
    DownloadCachedContentFile::queue(Attempt::first(file.id), 0).await
}

/// A member movie, or an episode of a member series.
pub(crate) enum Member<'a> {
    Channel(&'a StreamChannel),
    Episode(&'a StreamEpisode, &'a Series),
}

impl Member<'_> {
    fn item(&self) -> Item<'_> {
        match self {
            Self::Channel(channel) => Item::Channel(channel),
            Self::Episode(episode, _) => Item::Episode(episode),
        }
    }

    fn morph(&self) -> &'static str {
        match self {
            Self::Channel(_) => "App\\Models\\Channel",
            Self::Episode(..) => "App\\Models\\Episode",
        }
    }

    fn id(&self) -> i64 {
        match self {
            Self::Channel(channel) => channel.id(),
            Self::Episode(episode, _) => episode.id(),
        }
    }

    fn playlist_id(&self) -> Option<i64> {
        match self {
            Self::Channel(channel) => channel.row.playlist_id,
            Self::Episode(episode, _) => Some(episode.row.playlist_id),
        }
        .filter(|id| *id != 0)
    }

    /// `cacheSourceUrl()`: a channel's custom URL first.
    fn source_url(&self) -> String {
        match self {
            Self::Channel(channel) => channel
                .row
                .url_custom
                .clone()
                .filter(|url| !url.is_empty() && url != "0")
                .or_else(|| channel.row.url.clone())
                .unwrap_or_default(),
            Self::Episode(episode, _) => episode.row.url.clone().unwrap_or_default(),
        }
    }

    /// `canCache()`: a VOD movie or an episode, on a playlist, with a source that isn't an
    /// HLS manifest.
    fn can_cache(&self) -> bool {
        if let Self::Channel(channel) = self
            && !channel.is_vod()
        {
            return false;
        }
        source_cacheable(self.playlist_id(), &self.source_url())
    }

    /// `$item->cachedContentFile()->first()`.
    async fn own_file(&self) -> laravel::Result<Option<CachedContentFile>> {
        CachedContentFile::query()
            .filter(CachedContentFile::cacheable_type.eq(self.morph()) & CachedContentFile::cacheable_id.eq(self.id()))
            .first()
            .await
    }

    /// `Channel::getTmdbId()`: the column, then the provider's info and movie data.
    pub(crate) fn movie_tmdb_id(channel: &StreamChannel) -> i64 {
        if let Some(id) = &channel.row.tmdb_id {
            return crate::support::numbers::int(id);
        }
        let from = |data: &Option<Value>, key: &str| {
            data.as_ref()
                .and_then(|data| data.get(key))
                .filter(|value| !value.is_null())
                .cloned()
        };
        from(&channel.row.info, "tmdb_id")
            .or_else(|| from(&channel.row.info, "tmdb"))
            .or_else(|| from(&channel.row.movie_data, "tmdb_id"))
            .or_else(|| from(&channel.row.movie_data, "tmdb"))
            .map_or(0, |id| php::int(&id))
    }

    /// `CachedContentFile::buildAttributes()` with `$automatic` (owned by dynamic groups):
    /// identity, fingerprint and display title.
    async fn attributes(&self) -> laravel::Result<Option<Attributes>> {
        let Some((morph, id, _, fingerprint)) = cached::identity(&self.item()).await? else {
            return Ok(None);
        };
        let (content_type, tmdb_id, tvdb_id, season_number, episode_number, title) = match self {
            Self::Channel(channel) => {
                let (tmdb, tvdb) = cached::external_ids("channels", channel.id()).await?;
                let row = &channel.row;
                // The display title: `??`, so an empty title still wins
                let display = row
                    .title_custom
                    .clone()
                    .or_else(|| row.title.clone())
                    .or_else(|| row.name_custom.clone())
                    .or_else(|| row.name.clone())
                    .unwrap_or_default();
                ("movie", tmdb, tvdb, None, None, strings::trim(&display).to_owned())
            }
            Self::Episode(episode, series) => {
                let (series_tmdb, series_tvdb) = cached::external_ids("series", series.id).await?;
                let row = &episode.row;
                let tmdb = series_tmdb.or_else(|| row.tmdb_id.map(|id| id.to_string()));
                let code = format!("S{:02}E{:02}", row.season.unwrap_or(0), row.episode_num.unwrap_or(0));
                let series_name = strings::trim(series.name.as_deref().unwrap_or_default()).to_owned();
                let own = strings::trim(row.title.as_deref().unwrap_or_default()).to_owned();
                // `array_filter()` drops empty parts, and "0"
                let parts: Vec<String> = [series_name, code, own]
                    .into_iter()
                    .filter(|part| !part.is_empty() && part != "0")
                    .collect();
                let title = strings::trim(&parts.join(" - ")).to_owned();
                ("episode", tmdb, series_tvdb, row.season, row.episode_num, title)
            }
        };
        let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
        Ok(Some(Attributes {
            cacheable_type: morph,
            cacheable_id: id,
            content_type,
            tmdb_id: non_empty(tmdb_id),
            tvdb_id: non_empty(tvdb_id),
            season_number,
            episode_number,
            content_fingerprint: fingerprint,
            title: (!title.is_empty()).then(|| title.chars().take(500).collect()),
        }))
    }
}

/// A new row's columns from its item.
struct Attributes {
    cacheable_type: &'static str,
    cacheable_id: i64,
    content_type: &'static str,
    tmdb_id: Option<String>,
    tvdb_id: Option<String>,
    season_number: Option<i32>,
    episode_number: Option<i32>,
    content_fingerprint: String,
    title: Option<String>,
}

/// Sonarr's view of a series for this run (`seriesState()`).
#[derive(Clone)]
struct SeriesState {
    integration: Arc<ArrIntegration>,
    tvdb_id: i64,
    /// The series' id in Sonarr's library, when it's there.
    library_id: Option<i64>,
    /// Added this run (rather than already in the library).
    added: bool,
    /// Whether each library episode has a file, read once (`episodeFiles()`).
    files: Option<Arc<EpisodeStatus>>,
}

/// One group's auto-cache run, with what it learned about the owner's Arrs along the way.
struct Run<'a> {
    playlist: &'a GroupPlaylist,
    group_id: i64,
    timezone: &'a TimeZone,
    /// `CachedContentManagedBy`: who owns the rows this run creates.
    owner: &'static str,
    /// An automatic cache (a dynamic group or playback prefetch), or a user's Cache Now.
    automatic: bool,
    /// Whether new titles may go to a caching Radarr or Sonarr (`$viaArr`).
    via_arr: bool,
    counts: Counts,
    /// The caching Radarr or Sonarr, by type.
    integrations: HashMap<&'static str, Option<Arc<ArrIntegration>>>,
    /// Integrations that failed this run, so they aren't asked again.
    unreachable: HashSet<i64>,
    /// Sonarr's view of each series, looked up once.
    series: HashMap<i64, Option<SeriesState>>,
}

/// `QueueDynamicGroupCacheDownloads::handle()`: the group's auto-cache queued, or `None` when
/// the group is gone.
pub async fn dispatch_for_dynamic_group(group_id: i64, timezone: &TimeZone) -> laravel::Result<Option<Counts>> {
    let Some(group) = Group::query().filter(Group::id.eq(group_id)).first().await? else {
        return Ok(None);
    };
    let settings = CacheSettings::of(&group).await?;
    let Some(settings) = settings.filter(|settings| settings.enabled) else {
        return Ok(Some(Counts::default()));
    };
    if !cached::is_enabled(&GeneralSettings::load().await?) {
        return Ok(Some(Counts::default()));
    }
    let Some(playlist) = GroupPlaylist::query()
        .filter(GroupPlaylist::id.eq(group.playlist_id))
        .first()
        .await?
    else {
        return Ok(Some(Counts::default()));
    };

    let mut run = Run {
        playlist: &playlist,
        group_id,
        timezone,
        owner: MANAGED_BY_GROUP,
        automatic: true,
        via_arr: true,
        counts: Counts::default(),
        integrations: HashMap::new(),
        unreachable: HashSet::new(),
        series: HashMap::new(),
    };
    if group.kind == "series" {
        for series in member_series(group_id, settings.max_items).await? {
            for episode in latest_season(series.id).await? {
                run.dispatch_group_item(&Member::Episode(&episode, &series), settings.never_expire)
                    .await?;
            }
        }
    } else {
        for channel in member_channels(group_id, settings.max_items).await? {
            run.dispatch_group_item(&Member::Channel(&channel), settings.never_expire)
                .await?;
            if settings.never_expire {
                keep_arr_movie(playlist.user_id, Member::movie_tmdb_id(&channel)).await?;
            }
        }
    }
    Ok(Some(run.counts))
}

/// `prefetchUpcomingEpisodes()`: the next `cache_prefetch_episodes` episodes after this one
/// queued, owned by the prefetch (released after the playlist's keep days without playback).
/// Existing manual, group or shared copies are left as they are, and episodes with a media
/// server match are skipped, like a group's auto-cache. Never sent to an Arr.
pub async fn prefetch_upcoming_episodes(episode_id: i64, timezone: &TimeZone) -> laravel::Result<Counts> {
    let mut counts = Counts::default();
    let Some(episode) = Episode::query().filter(Episode::id.eq(episode_id)).first().await? else {
        return Ok(counts);
    };
    let Some(playlist) = GroupPlaylist::query()
        .filter(GroupPlaylist::id.eq(episode.playlist_id))
        .first()
        .await?
    else {
        return Ok(counts);
    };
    let limit = u64::try_from(playlist.cache_prefetch_episodes).unwrap_or(0);
    if limit < 1 || !cached::is_enabled(&GeneralSettings::load().await?) {
        return Ok(counts);
    }
    let Some(upcoming) = episode.upcoming_in_series() else {
        return Ok(counts);
    };
    let upcoming = upcoming.limit(limit).get().await?;
    let Some(series) = Series::query()
        .filter(Series::id.eq(episode.series_id.unwrap_or_default()))
        .first()
        .await?
    else {
        return Ok(counts);
    };

    let mut run = Run {
        playlist: &playlist,
        // Only a group's run links its files to the group
        group_id: 0,
        timezone,
        owner: MANAGED_BY_PREFETCH,
        automatic: true,
        via_arr: false,
        counts: Counts::default(),
        integrations: HashMap::new(),
        unreachable: HashSet::new(),
        series: HashMap::new(),
    };
    for row in upcoming {
        let next = StreamEpisode { row };
        if media_source::has_eligible_episode_match(&next).await? {
            continue;
        }
        let result = run.dispatch(&Member::Episode(&next, &series)).await?;
        counts.add(result);
    }
    Ok(counts)
}

/// What a Cache Now queues: VOD channels, episodes, or series (every episode, or only some
/// seasons').
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Vod,
    Episodes,
    Series,
}

impl Pick {
    /// The panel's `type`: `vod`, `episode`/`episodes` or `series`.
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "vod" => Some(Self::Vod),
            "episode" | "episodes" => Some(Self::Episodes),
            "series" => Some(Self::Series),
            _ => None,
        }
    }
}

/// A Cache Now's runs, one per playlist its items are on.
struct Manual<'a> {
    enabled: bool,
    /// `false` for `cache:content`, which always caches from the provider.
    via_arr: bool,
    playlists: &'a HashMap<i64, GroupPlaylist>,
    runs: HashMap<i64, Run<'a>>,
    timezone: &'a TimeZone,
}

impl<'a> Manual<'a> {
    /// The run of the playlist an item is on, or `None` when it isn't on one.
    fn run(&mut self, playlist_id: Option<i64>) -> Option<&mut Run<'a>> {
        let playlist = self.playlists.get(&playlist_id?)?;
        let timezone = self.timezone;
        Some(self.runs.entry(playlist.id).or_insert_with(|| Run {
            playlist,
            group_id: 0,
            timezone,
            owner: MANAGED_BY_GROUP,
            automatic: false,
            via_arr: self.via_arr,
            counts: Counts::default(),
            integrations: HashMap::new(),
            unreachable: HashSet::new(),
            series: HashMap::new(),
        }))
    }

    /// `dispatch($item)`.
    async fn dispatch(&mut self, member: &Member<'_>) -> laravel::Result<Dispatched> {
        if !self.enabled {
            return Ok(Dispatched::Disabled);
        }
        match self.run(member.playlist_id()) {
            Some(run) => run.dispatch(member).await,
            // `canCache()`: not on a playlist
            None => Ok(Dispatched::Unavailable),
        }
    }

    /// `dispatchSeries()`: every episode of the series (or of `only_seasons`), or the whole
    /// series to Sonarr with those seasons monitored when it handles caching.
    async fn dispatch_series(
        &mut self,
        series: &Series,
        only_seasons: Option<&[i64]>,
        counts: &mut Counts,
    ) -> laravel::Result<()> {
        if !self.enabled {
            counts.add(Dispatched::Disabled);
            return Ok(());
        }
        let mut query =
            Episode::query().filter(Episode::series_id.eq(series.id) & Episode::is_aio_failover_clone.eq(false));
        if let Some(seasons) = only_seasons {
            let seasons: Vec<i32> = seasons
                .iter()
                .filter_map(|season| i32::try_from(*season).ok())
                .collect();
            query = query.filter(Episode::season.is_in(seasons));
        }
        let episodes = query
            .order_by(Episode::season)
            .order_by(Episode::episode_num)
            .get()
            .await?;
        let mut seasons: Vec<i64> = episodes
            .iter()
            .filter_map(|episode| episode.season.map(i64::from))
            .collect();
        seasons.dedup();
        if only_seasons.is_some() && seasons.is_empty() {
            return Ok(());
        }
        // `requestSeries()`
        let added = match self.run(series.playlist_id) {
            Some(run) => run
                .series_state(series, Some(&seasons))
                .await?
                .is_some_and(|state| state.added),
            None => false,
        };
        if added {
            counts.0[Dispatched::SentToArr as usize] += i64::try_from(episodes.len()).unwrap_or_default();
            return Ok(());
        }
        for row in episodes {
            let episode = StreamEpisode { row };
            counts.add(self.dispatch(&Member::Episode(&episode, series)).await?);
        }
        Ok(())
    }
}

/// The playlists of these ids, by id.
async fn playlists_of(ids: impl IntoIterator<Item = i64>) -> laravel::Result<HashMap<i64, GroupPlaylist>> {
    let mut ids: Vec<i64> = ids.into_iter().filter(|id| *id != 0).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(GroupPlaylist::query()
        .filter(GroupPlaylist::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id, playlist))
        .collect())
}

/// `CacheNow` and `QueueCachedContentDownloads`: the user's picks queued (`dispatchMany()`,
/// or `dispatchManySeries()` with `only_seasons`), each only when it's theirs (any of them
/// with no user, for a Cache Now already checked).
pub async fn cache_now(
    pick: Pick,
    ids: &[i64],
    user_id: Option<i64>,
    only_seasons: Option<&[i64]>,
    timezone: &TimeZone,
) -> laravel::Result<Counts> {
    let enabled = cached::is_enabled(&GeneralSettings::load().await?);
    let mut counts = Counts::default();
    match pick {
        Pick::Vod => {
            let channels: Vec<StreamChannel> = db::table("channels")
                .filter(col("id").is_in(ids.to_vec()) & col("is_aio_failover_clone").eq(false))
                .when(user_id.is_some(), |query| query.filter(col("user_id").eq(user_id)))
                .order_by(col("id").asc())
                .get()
                .await?;
            let playlists = playlists_of(channels.iter().filter_map(|channel| channel.row.playlist_id)).await?;
            let mut manual = Manual {
                enabled,
                via_arr: true,
                playlists: &playlists,
                runs: HashMap::new(),
                timezone,
            };
            for channel in &channels {
                counts.add(manual.dispatch(&Member::Channel(channel)).await?);
            }
        }
        Pick::Episodes => {
            let mut query =
                Episode::query().filter(Episode::id.is_in(ids.to_vec()) & Episode::is_aio_failover_clone.eq(false));
            if let Some(user_id) = user_id {
                query = query.filter(Episode::user_id.eq(user_id));
            }
            let episodes = query.order_by(Episode::id).get().await?;
            let mut series_ids: Vec<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
            series_ids.sort_unstable();
            series_ids.dedup();
            let series: HashMap<i64, Series> = Series::query()
                .filter(Series::id.is_in(series_ids))
                .get()
                .await?
                .into_iter()
                .map(|series| (series.id, series))
                .collect();
            let playlists = playlists_of(episodes.iter().map(|episode| episode.playlist_id)).await?;
            let mut manual = Manual {
                enabled,
                via_arr: true,
                playlists: &playlists,
                runs: HashMap::new(),
                timezone,
            };
            for row in episodes {
                let Some(owner) = row.series_id.and_then(|id| series.get(&id)) else {
                    counts.add(Dispatched::Unavailable);
                    continue;
                };
                let episode = StreamEpisode { row };
                counts.add(manual.dispatch(&Member::Episode(&episode, owner)).await?);
            }
        }
        Pick::Series => {
            let mut query = Series::query().filter(Series::id.is_in(ids.to_vec()));
            if let Some(user_id) = user_id {
                query = query.filter(Series::user_id.eq(user_id));
            }
            let series = query.order_by(Series::id).get().await?;
            let playlists = playlists_of(series.iter().filter_map(|series| series.playlist_id)).await?;
            let mut manual = Manual {
                enabled,
                via_arr: true,
                playlists: &playlists,
                runs: HashMap::new(),
                timezone,
            };
            for series in &series {
                manual.dispatch_series(series, only_seasons, &mut counts).await?;
            }
        }
    }
    Ok(counts)
}

/// `cache:content` for one playlist: every enabled VOD channel and episode queued as Cache Now
/// queues them, but always from the provider (`dispatch($item, viaArr: false)`). A dry run
/// counts the ones that can be cached and have no cache row yet. Returns how many were (or
/// would be) queued, and how many were skipped.
pub async fn cache_playlist(playlist_id: i64, dry_run: bool, timezone: &TimeZone) -> laravel::Result<(u64, u64)> {
    let enabled = cached::is_enabled(&GeneralSettings::load().await?);
    let playlists = playlists_of([playlist_id]).await?;
    let mut manual = Manual {
        enabled,
        via_arr: false,
        playlists: &playlists,
        runs: HashMap::new(),
        timezone,
    };
    let (mut queued, mut skipped) = (0, 0);
    let mut after = 0;
    loop {
        // Keyset pages rather than every row at once (`lazyById(500)`)
        let channels: Vec<StreamChannel> = db::table("channels")
            .filter(
                col("playlist_id").eq(playlist_id)
                    & col("is_vod").eq(true)
                    & col("enabled").eq(true)
                    & col("is_aio_failover_clone").eq(false)
                    & col("id").gt(after),
            )
            .order_by(col("id").asc())
            .limit(500)
            .get()
            .await?;
        let Some(last) = channels.last() else {
            break;
        };
        after = last.id();
        for channel in &channels {
            let member = Member::Channel(channel);
            let would_queue = if dry_run {
                member.can_cache() && member.own_file().await?.is_none()
            } else {
                manual.dispatch(&member).await? == Dispatched::Queued
            };
            if would_queue { queued += 1 } else { skipped += 1 }
        }
    }
    let mut after = 0;
    loop {
        let episodes = Episode::query()
            .filter(
                Episode::playlist_id.eq(playlist_id)
                    & Episode::enabled.eq(true)
                    & Episode::is_aio_failover_clone.eq(false)
                    & Episode::id.gt(after),
            )
            .order_by(Episode::id)
            .limit(500)
            .get()
            .await?;
        let Some(last) = episodes.last() else {
            break;
        };
        after = last.id;
        let mut series_ids: Vec<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
        series_ids.sort_unstable();
        series_ids.dedup();
        let series: HashMap<i64, Series> = Series::query()
            .filter(Series::id.is_in(series_ids))
            .get()
            .await?
            .into_iter()
            .map(|series| (series.id, series))
            .collect();
        for row in episodes {
            let Some(owner) = row.series_id.and_then(|id| series.get(&id)) else {
                skipped += 1;
                continue;
            };
            let episode = StreamEpisode { row };
            let member = Member::Episode(&episode, owner);
            let would_queue = if dry_run {
                member.can_cache() && member.own_file().await?.is_none()
            } else {
                manual.dispatch(&member).await? == Dispatched::Queued
            };
            if would_queue { queued += 1 } else { skipped += 1 }
        }
    }
    Ok((queued, skipped))
}

/// `cacheMembers()` for a VOD group: its enabled channels by rank.
pub(crate) async fn member_channels(group_id: i64, max_items: Option<u64>) -> laravel::Result<Vec<StreamChannel>> {
    let query = db::table("channels")
        .select(["channels.*"])
        .join(
            "dynamic_group_items",
            col("dynamic_group_items.item_id").eq(col("channels.id")),
        )
        .filter(
            col("dynamic_group_items.dynamic_group_id").eq(group_id)
                & col("dynamic_group_items.item_type").eq("App\\Models\\Channel")
                & col("channels.enabled").eq(true)
                // The editor's Channel model scope
                & col("channels.is_aio_failover_clone").eq(false),
        )
        .order_by(col("dynamic_group_items.position").asc());
    match max_items {
        Some(max) => query.limit(max).get().await,
        None => query.get().await,
    }
}

/// `cacheMembers()` for a series group: its enabled series by rank.
pub(crate) async fn member_series(group_id: i64, max_items: Option<u64>) -> laravel::Result<Vec<Series>> {
    let query = db::table("series")
        .select(["series.*"])
        .join(
            "dynamic_group_items",
            col("dynamic_group_items.item_id").eq(col("series.id")),
        )
        .filter(
            col("dynamic_group_items.dynamic_group_id").eq(group_id)
                & col("dynamic_group_items.item_type").eq("App\\Models\\Series")
                & col("series.enabled").eq(true),
        )
        .order_by(col("dynamic_group_items.position").asc());
    match max_items {
        Some(max) => query.limit(max).get().await,
        None => query.get().await,
    }
}

/// `$series->episodes()->inLatestSeason()`: the enabled episodes of the series' latest
/// enabled season, by episode number.
pub(crate) async fn latest_season(series_id: i64) -> laravel::Result<Vec<StreamEpisode>> {
    // The editor's latest-season subquery reads the table directly, failover clones included
    let latest = Episode::query()
        .filter(Episode::series_id.eq(series_id) & Episode::enabled.eq(true) & Episode::season.is_not_null())
        .order_by(Episode::season.desc())
        .first()
        .await?;
    let Some(season) = latest.and_then(|episode| episode.season) else {
        return Ok(Vec::new());
    };
    Ok(Episode::query()
        .filter(
            Episode::series_id.eq(series_id)
                & Episode::enabled.eq(true)
                & Episode::season.eq(season)
                & Episode::is_aio_failover_clone.eq(false),
        )
        .order_by(Episode::episode_num)
        .get()
        .await?
        .into_iter()
        .map(|row| StreamEpisode { row })
        .collect())
}

/// `ArrCacheMovie::keep()`: the owner's Radarrs stop tracking the movie for cleanup.
async fn keep_arr_movie(user_id: i64, tmdb_id: i64) -> laravel::Result<()> {
    let owned = db::table("arr_integrations")
        .select(["id"])
        .filter(col("user_id").eq(user_id));
    ArrCacheMovie::query()
        .filter(ArrCacheMovie::tmdb_id.eq(tmdb_id) & col("arr_integration_id").is_in(owned))
        .delete()
        .await?;
    Ok(())
}

impl Run<'_> {
    fn now(&self) -> Option<laravel::time::Timestamp> {
        Some(app_time::to_second(app_time::now(self.timezone)))
    }

    fn pivot_now(&self) -> laravel::time::civil::DateTime {
        app_time::column(app_time::instant(), self.timezone)
    }

    /// `dispatchGroupItem()`: one item queued, and the group linked to the file it manages
    /// (`dropped_at` cleared when the item is back). A Never expire rule keeps the file
    /// instead. Manual files and copies shared from another playlist are never linked.
    async fn dispatch_group_item(&mut self, member: &Member<'_>, never_expire: bool) -> laravel::Result<()> {
        let matched = match member {
            Member::Channel(channel) => media_source::has_eligible_channel_match(channel).await?,
            Member::Episode(episode, _) => media_source::has_eligible_episode_match(episode).await?,
        };
        if matched {
            if let Some(file) = member.own_file().await? {
                let now = self.pivot_now();
                db::table("cached_content_file_dynamic_groups")
                    .filter(
                        col("cached_content_file_id").eq(file.id)
                            & col("dynamic_group_id").eq(self.group_id)
                            & col("dropped_at").is_null(),
                    )
                    .update(Values::new().set("dropped_at", now).set("updated_at", now))
                    .await?;
            }
            return Ok(());
        }

        let result = self.dispatch(member).await?;
        self.counts.add(result);

        let Some(file) = member.own_file().await? else {
            return Ok(());
        };
        let mut managed_by = file.managed_by.clone();
        // A group rule outlives a playback prefetch, so the group takes over the file
        if managed_by.as_deref() == Some(MANAGED_BY_PREFETCH) {
            update!(CachedContentFile::query().filter(CachedContentFile::id.eq(file.id)) {
                managed_by: Some(MANAGED_BY_GROUP.to_owned()),
                updated_at: self.now(),
            })
            .await?;
            managed_by = Some(MANAGED_BY_GROUP.to_owned());
        }
        if managed_by.as_deref() != Some(MANAGED_BY_GROUP) {
            return Ok(());
        }
        if never_expire {
            // `keep()`: manual from now on
            update!(CachedContentFile::query().filter(CachedContentFile::id.eq(file.id)) {
                managed_by: None,
                updated_at: self.now(),
            })
            .await?;
            return Ok(());
        }
        // `syncWithoutDetaching()`: linked, or its link refreshed
        let now = self.pivot_now();
        db::table("cached_content_file_dynamic_groups")
            .upsert(
                vec![
                    Values::new()
                        .set("cached_content_file_id", file.id)
                        .set("dynamic_group_id", self.group_id)
                        .set("dropped_at", Option::<laravel::time::civil::DateTime>::None)
                        .set("created_at", now)
                        .set("updated_at", now),
                ],
                ["cached_content_file_id", "dynamic_group_id"],
                ["dropped_at", "updated_at"],
            )
            .await?;
        Ok(())
    }

    /// `dispatch()`: a new row and its download queued, unless the item is queued or cached
    /// already, or an Arr takes it. An automatic run's rows are owned by the run's owner, and
    /// it leaves a Failed row alone (its download already retried for a day). A Cache Now
    /// keeps an automatic row as manual, retries a Failed one, and sends a title still waiting
    /// on an Arr to the provider now.
    async fn dispatch(&mut self, member: &Member<'_>) -> laravel::Result<Dispatched> {
        if !member.can_cache() {
            return Ok(Dispatched::Unavailable);
        }
        if let Some(existing) = member.own_file().await? {
            if !self.automatic {
                // `keep()`
                if existing.managed_by.is_some() {
                    update!(CachedContentFile::query().filter(CachedContentFile::id.eq(existing.id)) {
                        managed_by: None,
                        updated_at: self.now(),
                    })
                    .await?;
                }
                if existing.source == "arr" {
                    // The Arr's own cleanup tracking is apart from the row, so keep it too
                    let tmdb_id = existing.tmdb_id.as_deref().map_or(0, crate::support::numbers::int);
                    if existing.content_type == "movie" && tmdb_id > 0 {
                        keep_arr_movie(existing.user_id.unwrap_or_default(), tmdb_id).await?;
                    }
                    let now = app_time::to_second(app_time::now(self.timezone));
                    return Ok(if arr_failback::fall_back(&existing, now).await? {
                        Dispatched::Queued
                    } else {
                        Dispatched::AlreadyQueued
                    });
                }
            }
            return Ok(match existing.status.as_str() {
                "pending" | "downloading" => Dispatched::AlreadyQueued,
                "completed" if cached::on_disk(existing.disk.as_deref(), existing.file_path.as_deref()) => {
                    Dispatched::AlreadyCached
                }
                "failed" if self.automatic => Dispatched::Unavailable,
                // Failed, or Completed with the file missing on disk
                _ => {
                    self.requeue(&existing).await?;
                    Dispatched::Queued
                }
            });
        }
        if cached::find_playable(member.item()).await?.is_some() {
            return Ok(Dispatched::AlreadyCached);
        }
        if self.via_arr
            && let Some(sent) = self.request_arr(member).await?
        {
            return Ok(sent);
        }

        let Some(attributes) = member.attributes().await? else {
            return Ok(Dispatched::Unavailable);
        };
        let now = self.now();
        let created = create!(CachedContentFile {
            uuid: laravel::str::uuid(),
            user_id: Some(self.playlist.user_id),
            playlist_id: Some(self.playlist.id),
            cacheable_type: attributes.cacheable_type.to_owned(),
            cacheable_id: attributes.cacheable_id,
            content_type: attributes.content_type.to_owned(),
            tmdb_id: attributes.tmdb_id,
            tvdb_id: attributes.tvdb_id,
            season_number: attributes.season_number,
            episode_number: attributes.episode_number,
            content_fingerprint: attributes.content_fingerprint,
            title: attributes.title,
            managed_by: self.automatic.then(|| self.owner.to_owned()),
            source: "provider".to_owned(),
            status: "pending".to_owned(),
            failure_count: 0,
            created_at: now,
            updated_at: now,
        })
        .await;
        let file = match created {
            Ok(file) => file,
            // A concurrent dispatch created the row first
            Err(error) if db::is_unique_violation(&error) => return Ok(Dispatched::AlreadyQueued),
            Err(error) => return Err(error),
        };
        DownloadCachedContentFile::queue(Attempt::first(file.id), 0).await?;
        Ok(Dispatched::Queued)
    }

    /// `requeue()`: a Completed row whose file is missing back to Pending, and queued again.
    async fn requeue(&self, file: &CachedContentFile) -> laravel::Result<()> {
        reset_and_queue(file, self.now()).await
    }

    /// `CachedContentArrService::request()`: `None` when the provider should be used.
    async fn request_arr(&mut self, member: &Member<'_>) -> laravel::Result<Option<Dispatched>> {
        match member {
            Member::Channel(channel) => self.request_movie(member, channel).await,
            Member::Episode(episode, series) => self.request_episode(member, episode, series).await,
        }
    }

    /// `requestMovie()`: a movie Radarr doesn't have is added (an automatic run's tracked for
    /// cleanup when that's on); one it has is left to it, unless a Cache Now finds it without a
    /// file. A Cache Now keeps the movie from cleanup.
    async fn request_movie(
        &mut self,
        member: &Member<'_>,
        channel: &StreamChannel,
    ) -> laravel::Result<Option<Dispatched>> {
        let Some(radarr) = self.integration("radarr").await? else {
            return Ok(None);
        };
        let tmdb_id = Member::movie_tmdb_id(channel);
        if tmdb_id <= 0 {
            return Ok(None);
        }
        if !self.automatic {
            keep_arr_movie(radarr.user_id.unwrap_or_default(), tmdb_id).await?;
        }
        let Some(movie) = self.lookup(&radarr, tmdb_id).await else {
            return Ok(None);
        };
        if movie.get("existsInLibrary") == Some(&Value::Bool(true)) {
            let has_file = movie.get("hasFile") == Some(&Value::Bool(true));
            return Ok((has_file || self.automatic).then_some(Dispatched::InArrLibrary));
        }
        let field = |key: &str| movie.get(key).cloned().unwrap_or(Value::Null);
        let mut payload = Map::new();
        payload.insert("tmdbId".into(), json!(tmdb_id));
        payload.insert("title".into(), field("title"));
        payload.insert("titleSlug".into(), field("titleSlug"));
        payload.insert("images".into(), field("images"));
        let Some(added) = self.add(&radarr, tmdb_id, &payload).await else {
            return Ok(None);
        };
        if self.automatic
            && radarr.cache_cleanup
            && let Some(movie_id) = added.get("id").filter(|id| !id.is_null())
        {
            self.track_arr_movie(&radarr, tmdb_id, php::int(movie_id)).await?;
        }
        self.track_for_failback(member, &radarr).await?;
        Ok(Some(Dispatched::SentToArr))
    }

    /// `ArrCacheMovie::updateOrCreate()`: saved only when something changed.
    async fn track_arr_movie(&self, radarr: &ArrIntegration, tmdb_id: i64, movie_id: i64) -> laravel::Result<()> {
        let tmdb_id = i32::try_from(tmdb_id).unwrap_or_default();
        let movie_id = i32::try_from(movie_id).unwrap_or_default();
        let existing = ArrCacheMovie::query()
            .filter(ArrCacheMovie::arr_integration_id.eq(radarr.id) & ArrCacheMovie::tmdb_id.eq(tmdb_id))
            .first()
            .await?;
        match existing {
            Some(tracked) if tracked.arr_movie_id == movie_id && tracked.left_at.is_none() => {}
            Some(tracked) => {
                update!(ArrCacheMovie::query().filter(ArrCacheMovie::id.eq(tracked.id)) {
                    arr_movie_id: movie_id,
                    left_at: None,
                    updated_at: self.now(),
                })
                .await?;
            }
            None => {
                let now = self.now();
                create!(ArrCacheMovie {
                    arr_integration_id: radarr.id,
                    tmdb_id,
                    arr_movie_id: movie_id,
                    created_at: now,
                    updated_at: now,
                })
                .await?;
            }
        }
        Ok(())
    }

    /// `requestEpisode()`: an automatic run adds the series to Sonarr with only the episode's
    /// season monitored, and leaves one Sonarr has to it. A Cache Now requests the episode
    /// when the library hasn't the series, and leaves it to Sonarr only when it has its file.
    async fn request_episode(
        &mut self,
        member: &Member<'_>,
        episode: &StreamEpisode,
        series: &Series,
    ) -> laravel::Result<Option<Dispatched>> {
        let season = i64::from(episode.row.season.unwrap_or(0));
        let add_seasons = self.automatic.then(|| vec![season]);
        let Some(state) = self.series_state(series, add_seasons.as_deref()).await? else {
            return Ok(None);
        };
        if state.added {
            self.track_for_failback(member, &state.integration).await?;
            return Ok(Some(Dispatched::SentToArr));
        }
        let number = i64::from(episode.row.episode_num.unwrap_or(0));
        let Some(library_id) = state.library_id else {
            let requested = match Arr::make(&state.integration) {
                Ok(sonarr) => sonarr
                    .request_episode(state.tvdb_id, season, number, None, None)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            if !requested {
                return Ok(None);
            }
            self.track_for_failback(member, &state.integration).await?;
            return Ok(Some(Dispatched::SentToArr));
        };
        if self.automatic {
            return Ok(Some(Dispatched::InArrLibrary));
        }
        let files = match state.files {
            Some(files) => files,
            None => {
                let files = Arc::new(match Arr::make(&state.integration) {
                    Ok(sonarr) => sonarr.episode_status(library_id).await.unwrap_or_default(),
                    Err(_) => EpisodeStatus::new(),
                });
                if let Some(Some(cached)) = self.series.get_mut(&series.id) {
                    cached.files = Some(files.clone());
                }
                files
            }
        };
        let has_file = files
            .get(&season)
            .and_then(|episodes| episodes.get(&number))
            .copied()
            .unwrap_or(false);
        Ok(has_file.then_some(Dispatched::InArrLibrary))
    }

    /// `seriesState()`: the series looked up in Sonarr once, and added with `add_seasons`
    /// monitored when it's missing and they're given. `None` when Sonarr can't be used for it.
    async fn series_state(
        &mut self,
        series: &Series,
        add_seasons: Option<&[i64]>,
    ) -> laravel::Result<Option<SeriesState>> {
        if let Some(state) = self.series.get(&series.id) {
            return Ok(state.clone());
        }
        let sonarr = self.integration("sonarr").await?;
        let tvdb_id = series_tvdb_id(series);
        let lookup = match &sonarr {
            Some(sonarr) if tvdb_id > 0 => self.lookup(sonarr, tvdb_id).await,
            _ => None,
        };
        let (Some(sonarr), Some(lookup)) = (sonarr, lookup) else {
            self.series.insert(series.id, None);
            return Ok(None);
        };
        let library_id = lookup.get("libraryId").filter(|id| !id.is_null()).map(php::int);
        let mut state = Some(SeriesState {
            integration: sonarr.clone(),
            tvdb_id,
            library_id,
            added: false,
            files: None,
        });
        if library_id.is_none()
            && let Some(add_seasons) = add_seasons
        {
            let seasons: Vec<Value> = lookup
                .get("seasons")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|season| season.is_object())
                .map(|entry| {
                    let number = entry.get("seasonNumber").map_or(0, php::int);
                    json!({"seasonNumber": number, "monitored": add_seasons.contains(&number)})
                })
                .collect();
            let monitored = seasons.iter().any(|entry| entry["monitored"] == Value::Bool(true));
            let field = |key: &str| lookup.get(key).cloned().unwrap_or(Value::Null);
            let mut payload = Map::new();
            payload.insert("tvdbId".into(), json!(tvdb_id));
            payload.insert("title".into(), field("title"));
            payload.insert("titleSlug".into(), field("titleSlug"));
            payload.insert("seasons".into(), Value::Array(seasons));
            let added = monitored && self.add(&sonarr, tvdb_id, &payload).await.is_some();
            state = added.then_some(SeriesState {
                integration: sonarr,
                tvdb_id,
                library_id,
                added: true,
                files: None,
            });
        }
        self.series.insert(series.id, state.clone());
        Ok(state)
    }

    /// `integration()`: the owner's enabled caching Radarr or Sonarr (the one marked as the
    /// caching default, else the oldest), when the playlist prefers media server sources and
    /// it hasn't failed this run.
    async fn integration(&mut self, kind: &'static str) -> laravel::Result<Option<Arc<ArrIntegration>>> {
        if !self.playlist.prefer_media_server_sources {
            return Ok(None);
        }
        if !self.integrations.contains_key(kind) {
            let found = ArrIntegration::query()
                .filter(
                    ArrIntegration::user_id.eq(self.playlist.user_id)
                        & ArrIntegration::r#type.eq(kind)
                        & ArrIntegration::enabled.eq(true)
                        & ArrIntegration::cache_enabled.eq(true),
                )
                .order_by(ArrIntegration::is_default_cache_target.desc())
                .order_by(ArrIntegration::id)
                .first()
                .await?;
            self.integrations.insert(kind, found.map(Arc::new));
        }
        Ok(self.integrations[kind]
            .clone()
            .filter(|integration| !self.unreachable.contains(&integration.id)))
    }

    /// `lookup()`: the Arr's entry for a TMDB (Radarr) or TVDB (Sonarr) id, or `None` when it
    /// doesn't know the title. An unreachable Arr is skipped for the rest of the run.
    async fn lookup(&mut self, integration: &ArrIntegration, external_id: i64) -> Option<Value> {
        let (prefix, key) = if integration.is_radarr() {
            ("tmdb:", "tmdbId")
        } else {
            ("tvdb:", "tvdbId")
        };
        let results = match Arr::make(integration) {
            Ok(arr) => arr.search(&format!("{prefix}{external_id}")).await,
            Err(error) => Err(error),
        };
        match results {
            Ok(results) => results
                .into_iter()
                .find(|result| result.get(key).map_or(0, php::int) == external_id),
            Err(error) => {
                self.unreachable.insert(integration.id);
                tracing::warn!(
                    integration_id = integration.id,
                    "Cache request lookup failed, using the provider: {error}"
                );
                None
            }
        }
    }

    /// `add()`: what the Arr created, or `None` when it couldn't be added. A rejected add
    /// still counts (as `[]`) when the title is in the library now: two dynamic groups
    /// sharing a member can race to add it.
    async fn add(
        &mut self,
        integration: &ArrIntegration,
        external_id: i64,
        payload: &Map<String, Value>,
    ) -> Option<Value> {
        if let Ok(arr) = Arr::make(integration)
            && let Some(created) = arr.add(payload).await
        {
            return Some(created);
        }
        let exists = self
            .lookup(integration, external_id)
            .await
            .is_some_and(|title| title.get("existsInLibrary") == Some(&Value::Bool(true)));
        if exists {
            return Some(json!([]));
        }
        tracing::warn!(
            integration_id = integration.id,
            "Cache request could not be added, using the provider"
        );
        None
    }

    /// `trackForFailback()`: an Arr request recorded on an integration with "Fail back to the
    /// provider" on, so the sweep can hand the title to the provider when the Arr can't
    /// deliver. A row for the same item is never created twice.
    async fn track_for_failback(&self, member: &Member<'_>, integration: &ArrIntegration) -> laravel::Result<()> {
        if !integration.cache_failback || member.playlist_id().is_none() {
            return Ok(());
        }
        let Some(attributes) = member.attributes().await? else {
            return Ok(());
        };
        let now = self.now();
        let created = create!(CachedContentFile {
            uuid: laravel::str::uuid(),
            user_id: Some(self.playlist.user_id),
            playlist_id: Some(self.playlist.id),
            cacheable_type: attributes.cacheable_type.to_owned(),
            cacheable_id: attributes.cacheable_id,
            content_type: attributes.content_type.to_owned(),
            tmdb_id: attributes.tmdb_id,
            tvdb_id: attributes.tvdb_id,
            season_number: attributes.season_number,
            episode_number: attributes.episode_number,
            content_fingerprint: attributes.content_fingerprint,
            title: attributes.title,
            managed_by: self.automatic.then(|| MANAGED_BY_GROUP.to_owned()),
            source: "arr".to_owned(),
            status: "pending".to_owned(),
            failure_count: 0,
            arr_integration_id: Some(integration.id),
            arr_requested_at: now,
            created_at: now,
            updated_at: now,
        })
        .await;
        match created {
            // A concurrent dispatch created the row first
            Err(error) if !db::is_unique_violation(&error) => Err(error),
            _ => Ok(()),
        }
    }
}

/// `(int) ($series->getMovieDbIds()['tvdb'] ?? 0)`: the column, then the metadata's.
fn series_tvdb_id(series: &Series) -> i64 {
    if let Some(id) = &series.tvdb_id {
        return crate::support::numbers::int(id);
    }
    let from = |key: &str| {
        series
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(key))
            .filter(|value| !value.is_null())
            .cloned()
    };
    from("tvdb_id").or_else(|| from("tvdb")).map_or(0, |id| php::int(&id))
}
