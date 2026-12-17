//! `MergeEpisodes` for the sync pipeline's Series Merge phase: link the same series across a
//! playlist and its failover playlists (by TMDB ID, else TVDB ID), pair their episodes as
//! failovers (`SeriesFailoverLinker::pairEpisodes()`), then pair the remaining episodes by
//! their own TMDB ID.
//!
//! The sync pipeline resolves the merge's playlists (`AutoMerge::series_merge()`), as the
//! editor's merge actions do; `jobs::MergePlaylistSeries` sends the notification and completes
//! the phase.

use std::collections::{HashMap, HashSet};

use laravel::db::{self, col};
use laravel::model::{create, update};
use laravel::stream::TryStreamExt;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::jobs::ProcessSeriesMetadata;
use crate::models::{Episode, EpisodeFailover, Series, SeriesFailover};
use crate::support::{app_time, php_cache};

/// What `MergeEpisodes::rustOptions()` sends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub user_id: i64,
    /// The merge's playlists in priority order (`$mergePlaylistIds`).
    pub playlist_ids: Vec<i64>,
    #[serde(default)]
    pub deactivate_failover_episodes: bool,
    #[serde(default)]
    pub force_complete_remerge: bool,
}

/// The counts the PHP job's notification reports.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub linked_series: u64,
    pub processed_episodes: u64,
    pub deactivated_episodes: u64,
}

/// What the merge reads of a series (`select(['id', 'playlist_id', 'tmdb_id', 'tvdb_id'])`).
#[derive(Clone)]
struct SeriesRow {
    id: i64,
    playlist_id: Option<i64>,
}

/// What the merge reads of an episode.
#[derive(Clone)]
struct EpisodeRow {
    id: i64,
    playlist_id: i64,
    series_id: Option<i64>,
    tmdb_id: Option<i32>,
    season: Option<i32>,
    episode_num: Option<i32>,
    enabled: bool,
}

impl From<Episode> for EpisodeRow {
    fn from(episode: Episode) -> Self {
        Self {
            id: episode.id,
            playlist_id: episode.playlist_id,
            series_id: episode.series_id,
            tmdb_id: episode.tmdb_id,
            season: episode.season,
            episode_num: episode.episode_num,
            enabled: episode.enabled,
        }
    }
}

#[derive(db::FromRow)]
struct UngroupedEpisode {
    id: i64,
    playlist_id: i64,
    series_id: Option<i64>,
    tmdb_id: Option<i32>,
    enabled: bool,
}

/// A row of `$episode->failoverEpisodes()`.
#[derive(db::FromRow)]
struct FailoverEpisode {
    id: i64,
    enabled: bool,
}

#[derive(Clone, Copy)]
enum SeriesKey {
    Tmdb,
    Tvdb,
}

pub async fn merge(options: &Options, timezone: &TimeZone) -> laravel::Result<Counts> {
    let mut merge = Merge {
        options,
        timezone,
        priority: options
            .playlist_ids
            .iter()
            .enumerate()
            .map(|(position, id)| (*id, position))
            .collect(),
        grouped_series: HashSet::new(),
        counts: Counts::default(),
    };
    if !options.playlist_ids.is_empty() {
        merge.link_series_groups(SeriesKey::Tmdb).await?;
        merge.link_series_groups(SeriesKey::Tvdb).await?;
        merge.link_ungrouped_episodes_by_tmdb_id().await?;
    }
    Ok(merge.counts)
}

struct Merge<'a> {
    options: &'a Options,
    timezone: &'a TimeZone,
    /// playlist id => priority (lower wins)
    priority: HashMap<i64, usize>,
    /// Series placed in a series-level group during this run.
    grouped_series: HashSet<i64>,
    counts: Counts,
}

impl Merge<'_> {
    fn priority_of(&self, playlist_id: Option<i64>) -> usize {
        playlist_id
            .and_then(|id| self.priority.get(&id).copied())
            .unwrap_or(usize::MAX)
    }

    /// `sortByPlaylistPriority()`: playlist priority, then id.
    fn sort_series(&self, mut items: Vec<SeriesRow>) -> Vec<SeriesRow> {
        items.sort_by_key(|item| (self.priority_of(item.playlist_id), item.id));
        items
    }

    fn sort_episodes(&self, mut items: Vec<EpisodeRow>) -> Vec<EpisodeRow> {
        items.sort_by_key(|item| (self.priority_of(Some(item.playlist_id)), item.id));
        items
    }

    fn is_grouped(&self, episode: &EpisodeRow) -> bool {
        episode
            .series_id
            .is_some_and(|series_id| self.grouped_series.contains(&series_id))
    }

    /// `linkSeriesGroups()`: the merge's series ordered by an identity column, one group of
    /// equal values at a time.
    async fn link_series_groups(&mut self, key: SeriesKey) -> laravel::Result<()> {
        let mut query = Series::query().filter(
            Series::user_id.eq(self.options.user_id)
                & Series::playlist_id.is_in(self.options.playlist_ids.iter().copied())
                // AIOStreams series manage their own episode failovers
                & Series::aio_integration_id.is_null(),
        );
        query = match key {
            SeriesKey::Tmdb => query
                .filter(Series::tmdb_id.is_not_null())
                .order_by(Series::tmdb_id.asc()),
            SeriesKey::Tvdb => query
                .filter(Series::tmdb_id.is_null() & Series::tvdb_id.is_not_null() & Series::tvdb_id.ne(""))
                .order_by(Series::tvdb_id.asc()),
        };
        let mut rows = query.order_by(Series::id.asc()).cursor();

        let mut group: Vec<SeriesRow> = Vec::new();
        let mut current: Option<String> = None;
        while let Some(series) = rows.try_next().await? {
            let value = match key {
                SeriesKey::Tmdb => series.tmdb_id.clone(),
                SeriesKey::Tvdb => series.tvdb_id.clone(),
            }
            .unwrap_or_default();
            if current.as_ref().is_some_and(|current| *current != value) {
                if group.len() > 1 {
                    self.link_series_group(std::mem::take(&mut group)).await?;
                }
                group.clear();
            }
            current = Some(value);
            group.push(SeriesRow {
                id: series.id,
                playlist_id: series.playlist_id,
            });
        }
        if group.len() > 1 {
            self.link_series_group(group).await?;
        }
        Ok(())
    }

    async fn link_series_group(&mut self, group: Vec<SeriesRow>) -> laravel::Result<()> {
        let ids: Vec<i64> = group.iter().map(|series| series.id).collect();
        self.grouped_series.extend(ids.iter().copied());

        let master = self.select_master_series(&group, &ids).await?;
        let failovers = self.sort_series(group.into_iter().filter(|series| series.id != master.id).collect());

        // The group is fully owned by this merge, so it is reconciled to exactly
        // master -> each other member
        SeriesFailover::query()
            .filter(
                SeriesFailover::series_id.is_in(ids.iter().copied())
                    & SeriesFailover::series_failover_id.is_in(ids.iter().copied())
                    & (SeriesFailover::series_id.ne(master.id) | SeriesFailover::series_failover_id.eq(master.id)),
            )
            .delete()
            .await?;

        let master_episodes = episodes_for_series(master.id).await?;
        let mut desired: HashSet<(i64, i64)> = HashSet::new();
        for (index, failover) in failovers.iter().enumerate() {
            let sort = index as i32 + 1;
            // `SeriesFailover::withoutEvents(fn () => updateOrCreate(...))`
            self.link_series(master.id, failover.id, sort).await?;
            self.counts.linked_series += 1;

            let failover_episodes = episodes_for_series(failover.id).await?;
            for (master_episode, failover_episode) in pair_episodes(&master_episodes, &failover_episodes) {
                desired.insert((master_episode.id, failover_episode.id));
                self.link_episode(master_episode.id, failover_episode.id, failover_episode.enabled, sort)
                    .await?;
            }
        }

        self.remove_stale_episode_links(&ids, &desired).await
    }

    /// `selectMasterSeries()`: by playlist priority, keeping a series that is already a
    /// failover inside this group out of the running unless re-merging completely.
    async fn select_master_series(&self, group: &[SeriesRow], ids: &[i64]) -> laravel::Result<SeriesRow> {
        let mut candidates = group.to_vec();
        if !self.options.force_complete_remerge {
            let existing: HashSet<i64> = SeriesFailover::query()
                .filter(
                    SeriesFailover::series_id.is_in(ids.iter().copied())
                        & SeriesFailover::series_failover_id.is_in(ids.iter().copied()),
                )
                .pluck(SeriesFailover::series_failover_id)
                .await?
                .into_iter()
                .collect();
            candidates.retain(|series| !existing.contains(&series.id));
            if candidates.is_empty() {
                candidates = group.to_vec();
            }
        }
        Ok(self.sort_series(candidates).swap_remove(0))
    }

    async fn link_series(&self, master: i64, failover: i64, sort: i32) -> laravel::Result<()> {
        let now = app_time::now(self.timezone);
        let existing = SeriesFailover::query()
            .filter(SeriesFailover::series_id.eq(master) & SeriesFailover::series_failover_id.eq(failover))
            .first()
            .await?;
        match existing {
            Some(mut link) => {
                if link.user_id != self.options.user_id || link.sort != Some(sort) {
                    link.update()
                        .user_id(self.options.user_id)
                        .sort(Some(sort))
                        .updated_at(Some(now))
                        .await?;
                }
            }
            None => {
                create!(SeriesFailover {
                    series_id: master,
                    series_failover_id: failover,
                    user_id: self.options.user_id,
                    sort: Some(sort),
                    created_at: now,
                    updated_at: now,
                })
                .await?;
            }
        }
        Ok(())
    }

    /// `linkEpisode()`: `SeriesFailoverLinker::linkEpisode()`'s `updateOrCreate`, then the
    /// optional deactivation of the failover.
    async fn link_episode(
        &mut self,
        master: i64,
        failover: i64,
        failover_enabled: bool,
        sort: i32,
    ) -> laravel::Result<()> {
        let now = app_time::now(self.timezone);
        save_episode_link(master, failover, self.options.user_id, sort, Some(now)).await?;

        if self.options.deactivate_failover_episodes && failover_enabled {
            // `$failover->update(['enabled' => false])`
            update!(Episode::query().filter(Episode::id.eq(failover)) {
                enabled: false,
                updated_at: Some(now),
            })
            .await?;
            self.counts.deactivated_episodes += 1;
        }
        self.counts.processed_episodes += 1;
        Ok(())
    }

    /// `removeStaleEpisodeLinks()`: links between the group's episodes the current pairing no
    /// longer produces. AIOStreams failover clones are hidden from Episode queries, so their
    /// links are never touched.
    async fn remove_stale_episode_links(
        &self,
        series_ids: &[i64],
        desired: &HashSet<(i64, i64)>,
    ) -> laravel::Result<()> {
        let episode_ids: Vec<i64> = Episode::query()
            .filter(Episode::series_id.is_in(series_ids.iter().copied()) & Episode::is_aio_failover_clone.eq(false))
            .pluck(Episode::id)
            .await?;
        if episode_ids.is_empty() {
            return Ok(());
        }
        let stale: Vec<i64> = EpisodeFailover::query()
            .filter(
                EpisodeFailover::episode_id.is_in(episode_ids.iter().copied())
                    & EpisodeFailover::episode_failover_id.is_in(episode_ids.iter().copied()),
            )
            .get()
            .await?
            .into_iter()
            .filter(|link| !desired.contains(&(link.episode_id, link.episode_failover_id)))
            .map(|link| link.id)
            .collect();
        if !stale.is_empty() {
            EpisodeFailover::query()
                .filter(EpisodeFailover::id.is_in(stale))
                .delete()
                .await?;
        }
        Ok(())
    }

    /// `linkUngroupedEpisodesByTmdbId()`: episodes pair by their own TMDB ID, except a pair
    /// whose series are both grouped (left to the series-level pass).
    async fn link_ungrouped_episodes_by_tmdb_id(&mut self) -> laravel::Result<()> {
        let playlist_ids = || self.options.playlist_ids.iter().copied();
        let existing_failovers: Vec<i64> =
            if self.options.force_complete_remerge || self.options.deactivate_failover_episodes {
                Vec::new()
            } else {
                // `whereHas('episode', …)->whereHas('episodeFailover', …)`
                let merge_episodes = || {
                    Episode::query()
                        .filter(Episode::playlist_id.is_in(playlist_ids()) & Episode::is_aio_failover_clone.eq(false))
                        .select_column(Episode::id)
                };
                EpisodeFailover::query()
                    .filter(
                        EpisodeFailover::user_id.eq(self.options.user_id)
                            & EpisodeFailover::episode_id.is_in(merge_episodes())
                            & EpisodeFailover::episode_failover_id.is_in(merge_episodes()),
                    )
                    .pluck(EpisodeFailover::episode_failover_id)
                    .await?
            };

        // `Episode::query()->select([...])->...->orderBy('tmdb_id')->orderBy('id')->cursor()`:
        // only the columns PHP selects, read up front as its buffered cursor holds them
        let mut query = db::table("episodes").filter(
            col("user_id").eq(self.options.user_id)
                & col("playlist_id").is_in(playlist_ids())
                & col("tmdb_id").is_not_null()
                & col("is_aio_failover_clone").eq(false),
        );
        if !existing_failovers.is_empty() {
            query = query.filter(col("id").is_not_in(existing_failovers));
        }
        let episodes: Vec<EpisodeRow> = query
            .order_by(col("tmdb_id").asc())
            .order_by(col("id").asc())
            .select(["id", "playlist_id", "series_id", "tmdb_id", "enabled"])
            .get::<UngroupedEpisode>()
            .await?
            .into_iter()
            .map(|episode| EpisodeRow {
                id: episode.id,
                playlist_id: episode.playlist_id,
                series_id: episode.series_id,
                tmdb_id: episode.tmdb_id,
                season: None,
                episode_num: None,
                enabled: episode.enabled,
            })
            .collect();

        let mut group: Vec<EpisodeRow> = Vec::new();
        let mut current: Option<i32> = None;
        for episode in episodes {
            if current.is_some() && current != episode.tmdb_id {
                if group.len() > 1 {
                    self.link_ungrouped_group(std::mem::take(&mut group)).await?;
                }
                group.clear();
            }
            current = episode.tmdb_id;
            group.push(episode);
        }
        if group.len() > 1 {
            self.link_ungrouped_group(group).await?;
        }
        Ok(())
    }

    async fn link_ungrouped_group(&mut self, group: Vec<EpisodeRow>) -> laravel::Result<()> {
        if group.iter().all(|episode| self.is_grouped(episode)) {
            return Ok(());
        }
        let sorted = self.sort_episodes(group);
        let master = sorted[0].clone();

        // Append after any links the series-level pass gave this master
        let mut sort: i32 = EpisodeFailover::query()
            .filter(EpisodeFailover::episode_id.eq(master.id))
            .max(EpisodeFailover::sort)
            .await?
            .flatten()
            .unwrap_or(0);

        for failover in sorted.iter().filter(|episode| episode.id != master.id) {
            if self.is_grouped(&master) && self.is_grouped(failover) {
                continue;
            }
            sort = self
                .append_episode_link(master.id, failover.id, failover.enabled, sort)
                .await?;

            // An unmatched master that picks up a matched group's episode also takes that
            // episode's own failovers
            if !self.is_grouped(&master) && self.is_grouped(failover) {
                for group_failover in self.failover_episodes(failover.id).await? {
                    if group_failover.id != master.id {
                        sort = self
                            .append_episode_link(master.id, group_failover.id, group_failover.enabled, sort)
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `$episode->failoverEpisodes()->whereIn('episodes.playlist_id', …)->get([...])`: the
    /// relation includes AIOStreams failover clones and orders by the link's sort.
    async fn failover_episodes(&self, episode_id: i64) -> laravel::Result<Vec<FailoverEpisode>> {
        db::table("episodes")
            .join(
                "episode_failovers",
                col("episode_failovers.episode_failover_id").eq(col("episodes.id")),
            )
            .filter(
                col("episode_failovers.episode_id").eq(episode_id)
                    & col("episodes.playlist_id").is_in(self.options.playlist_ids.iter().copied()),
            )
            .order_by(col("episode_failovers.sort").asc())
            .select(["episodes.id", "episodes.enabled"])
            .get()
            .await
    }

    /// `appendEpisodeLink()`: link after the master's existing links, leaving an existing
    /// link (and its order) alone. Returns the sort of the master's last link.
    async fn append_episode_link(
        &mut self,
        master: i64,
        failover: i64,
        failover_enabled: bool,
        sort: i32,
    ) -> laravel::Result<i32> {
        let exists = EpisodeFailover::query()
            .filter(EpisodeFailover::episode_id.eq(master) & EpisodeFailover::episode_failover_id.eq(failover))
            .exists()
            .await?;
        if exists {
            return Ok(sort);
        }
        self.link_episode(master, failover, failover_enabled, sort + 1).await?;
        Ok(sort + 1)
    }
}

/// `SeriesFailoverLinker::linkEpisode()`: the link's `updateOrCreate`, saved only when it changed.
async fn save_episode_link(
    master: i64,
    failover: i64,
    user_id: i64,
    sort: i32,
    now: Option<laravel::time::Timestamp>,
) -> laravel::Result<()> {
    let existing = EpisodeFailover::query()
        .filter(EpisodeFailover::episode_id.eq(master) & EpisodeFailover::episode_failover_id.eq(failover))
        .first()
        .await?;
    match existing {
        Some(mut link) => {
            if link.user_id != user_id || link.sort != Some(sort) {
                link.update().user_id(user_id).sort(Some(sort)).updated_at(now).await?;
            }
        }
        None => {
            create!(EpisodeFailover {
                episode_id: master,
                episode_failover_id: failover,
                user_id,
                sort: Some(sort),
                created_at: now,
                updated_at: now,
            })
            .await?;
        }
    }
    Ok(())
}

/// `SeriesFailoverLinker::REPAIR_COOLDOWN_SECONDS`: how long a play-time repair waits before
/// checking the same episode (or fetching the same backup) again.
const REPAIR_COOLDOWN_SECONDS: i64 = 600;

/// `SeriesFailoverLinker::repairEpisode()`: when a played episode with no failovers belongs to
/// a series with failover series, its series is paired now (an episode added since the last
/// merge, say), writing only this episode's links. Backups with no episodes yet get a metadata
/// fetch queued, so the next request can fail over.
pub async fn repair_episode(episode_id: i64, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(episode) = Episode::query()
        .filter(Episode::id.eq(episode_id) & Episode::is_aio_failover_clone.eq(false))
        .first()
        .await?
    else {
        return Ok(());
    };
    // Most episodes belong to series without failover series: one query, then out
    let Some(series_id) = episode.series_id.filter(|id| *id != 0) else {
        return Ok(());
    };
    if !SeriesFailover::query()
        .filter(SeriesFailover::series_id.eq(series_id))
        .exists()
        .await?
    {
        return Ok(());
    }
    if EpisodeFailover::query()
        .filter(EpisodeFailover::episode_id.eq(episode.id))
        .exists()
        .await?
    {
        return Ok(());
    }
    if !php_cache::add_number(
        &format!("series-failover-repair:{}", episode.id),
        1,
        REPAIR_COOLDOWN_SECONDS,
    )
    .await
    {
        return Ok(());
    }
    let Some(series) = Series::query().filter(Series::id.eq(series_id)).first().await? else {
        return Ok(());
    };

    let failover_series = failover_series(series.id).await?;

    // Backups with no episodes yet get one fetch per cooldown, however many of the series'
    // episodes are played
    for backup in &failover_series {
        let has_episodes = Episode::query()
            .filter(Episode::series_id.eq(*backup) & Episode::is_aio_failover_clone.eq(false))
            .exists()
            .await?;
        if !has_episodes
            && php_cache::add_number(&format!("series-failover-fetch:{backup}"), 1, REPAIR_COOLDOWN_SECONDS).await
        {
            ProcessSeriesMetadata {
                series_ids: Some(vec![*backup]),
                playlist_id: None,
                all_playlists: false,
                user_id: None,
                notify: false,
                overwrite_existing: false,
                sync_stream_files: Some(false),
                import: false,
            }
            .dispatch()
            .await?;
        }
    }

    link_episodes(&series, &failover_series, Some(episode.id), timezone).await?;
    Ok(())
}

/// `Series::failoverSeries()`: the linked series that still exist, in failover order.
async fn failover_series(series_id: i64) -> laravel::Result<Vec<i64>> {
    let mut failover_series = Vec::new();
    for link in SeriesFailover::query()
        .filter(SeriesFailover::series_id.eq(series_id))
        .order_by(SeriesFailover::sort.asc())
        .get()
        .await?
    {
        if Series::query()
            .filter(Series::id.eq(link.series_failover_id))
            .exists()
            .await?
        {
            failover_series.push(link.series_failover_id);
        }
    }
    Ok(failover_series)
}

/// `SeriesFailoverLinker::linkEpisodesForSeries()`: links the series' episodes to each of its
/// failover series' episodes, in failover order. Only adds or re-sorts links, never removes them.
pub async fn link_episodes_for_series(series: &Series, timezone: &TimeZone) -> laravel::Result<()> {
    let failover_series = failover_series(series.id).await?;
    link_episodes(series, &failover_series, None, timezone).await
}

/// `SeriesFailoverLinker::linkEpisodes()`: the whole series is paired, so duplicate keys are
/// judged as a full merge judges them, but with `only_episode` only that episode's links are
/// written.
async fn link_episodes(
    series: &Series,
    failover_series: &[i64],
    only_episode: Option<i64>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    if failover_series.is_empty() {
        return Ok(());
    }
    let master_episodes = episodes_for_series(series.id).await?;
    let now = Some(app_time::now(timezone));
    for (index, failover) in failover_series.iter().enumerate() {
        let failover_episodes = episodes_for_series(*failover).await?;
        for (master, backup) in pair_episodes(&master_episodes, &failover_episodes) {
            if only_episode.is_some_and(|id| id != master.id) {
                continue;
            }
            let sort = i32::try_from(index + 1).unwrap_or(i32::MAX);
            save_episode_link(master.id, backup.id, series.user_id.unwrap_or_default(), sort, now).await?;
        }
    }
    Ok(())
}

/// `SeriesFailoverLinker::unlinkEpisodes()`: drops the episode links between a series and the
/// series it's no longer linked to.
pub async fn unlink_episodes(series_id: i64, unlinked_series_ids: &[i64]) -> laravel::Result<()> {
    if unlinked_series_ids.is_empty() {
        return Ok(());
    }
    let episode_ids = |series: db::Condition| db::table("episodes").filter(series).select(["id"]);
    EpisodeFailover::query()
        .filter(EpisodeFailover::episode_id.is_in(episode_ids(col("series_id").eq(series_id))))
        .filter(
            EpisodeFailover::episode_failover_id
                .is_in(episode_ids(col("series_id").is_in(unlinked_series_ids.to_vec()))),
        )
        .delete()
        .await?;
    Ok(())
}

/// `SeriesFailoverLinker::episodesForSeries()`: no ORDER BY, as PHP reads them.
async fn episodes_for_series(series_id: i64) -> laravel::Result<Vec<EpisodeRow>> {
    Ok(Episode::query()
        .filter(Episode::series_id.eq(series_id) & Episode::is_aio_failover_clone.eq(false))
        .get()
        .await?
        .into_iter()
        .map(EpisodeRow::from)
        .collect())
}

/// `episodeTmdbKey()`: `empty($episode->tmdb_id) ? null : (string) (int) $episode->tmdb_id`
fn tmdb_key(episode: &EpisodeRow) -> Option<String> {
    episode.tmdb_id.filter(|id| *id != 0).map(|id| id.to_string())
}

/// `episodeNumberKey()`
fn number_key(episode: &EpisodeRow) -> Option<String> {
    match (episode.season, episode.episode_num) {
        (Some(season), Some(number)) if season != 0 && number != 0 => Some(format!("{season}:{number}")),
        _ => None,
    }
}

/// `uniqueIndex()`: episodes by key, leaving out keys more than one episode shares.
fn unique_index(
    episodes: &[EpisodeRow],
    key_for: impl Fn(&EpisodeRow) -> Option<String>,
) -> HashMap<String, &EpisodeRow> {
    let mut index = HashMap::new();
    let mut duplicates = HashSet::new();
    for episode in episodes {
        let Some(key) = key_for(episode) else { continue };
        if index.insert(key.clone(), episode).is_some() {
            duplicates.insert(key);
        }
    }
    index.retain(|key, _| !duplicates.contains(key));
    index
}

fn counts(episodes: &[EpisodeRow], key_for: impl Fn(&EpisodeRow) -> Option<String>) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for key in episodes.iter().filter_map(key_for) {
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

/// `SeriesFailoverLinker::pairEpisodes()`: by episode TMDB ID when both have one, else by
/// season and episode number. Ambiguous keys and already-paired masters are skipped.
fn pair_episodes<'a>(master: &'a [EpisodeRow], failover: &'a [EpisodeRow]) -> Vec<(&'a EpisodeRow, &'a EpisodeRow)> {
    let master_by_tmdb = unique_index(master, tmdb_key);
    let master_by_number = unique_index(master, number_key);
    let failover_tmdb_counts = counts(failover, tmdb_key);
    let failover_number_counts = counts(failover, number_key);

    let mut pairs = Vec::new();
    let mut paired_masters = HashSet::new();
    for failover_episode in failover {
        let mut found = None;
        let tmdb = tmdb_key(failover_episode);
        let number = number_key(failover_episode);

        if let Some(tmdb) = &tmdb
            && failover_tmdb_counts.get(tmdb) == Some(&1)
        {
            found = master_by_tmdb.get(tmdb).copied();
        }
        if found.is_none()
            && let Some(number) = &number
            && failover_number_counts.get(number) == Some(&1)
        {
            let candidate = master_by_number.get(number).copied();
            let candidate_tmdb = candidate.and_then(tmdb_key);
            // Don't pair by number when both sides carry conflicting TMDB IDs
            let conflicting = tmdb.is_some() && candidate_tmdb.is_some() && candidate_tmdb != tmdb;
            found = if conflicting { None } else { candidate };
        }

        let Some(master_episode) = found else { continue };
        if !paired_masters.insert(master_episode.id) {
            continue;
        }
        pairs.push((master_episode, failover_episode));
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: i64, tmdb: Option<i32>, season: i32, number: i32) -> EpisodeRow {
        EpisodeRow {
            id,
            playlist_id: 1,
            series_id: Some(1),
            tmdb_id: tmdb,
            season: Some(season),
            episode_num: Some(number),
            enabled: true,
        }
    }

    #[test]
    fn pairs_like_the_php_linker() {
        let master = vec![
            episode(1, Some(10), 1, 1),
            episode(2, None, 1, 2),
            episode(3, Some(30), 1, 3),
        ];
        let failover = vec![
            // TMDB match despite a different number
            episode(11, Some(10), 1, 9),
            // number match
            episode(12, None, 1, 2),
            // conflicting TMDB ids block the number match
            episode(13, Some(99), 1, 3),
        ];
        let pairs: Vec<(i64, i64)> = pair_episodes(&master, &failover)
            .into_iter()
            .map(|(master, failover)| (master.id, failover.id))
            .collect();
        assert_eq!(pairs, vec![(1, 11), (2, 12)]);
    }

    #[test]
    fn skips_ambiguous_keys() {
        let master = vec![episode(1, None, 1, 1), episode(2, None, 1, 1), episode(3, None, 1, 2)];
        let failover = vec![
            episode(11, None, 1, 1),
            episode(12, None, 1, 2),
            episode(13, None, 1, 2),
        ];
        assert!(pair_episodes(&master, &failover).is_empty());
    }
}
