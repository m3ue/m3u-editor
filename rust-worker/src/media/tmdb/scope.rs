//! `FetchTmdbIds`' scope: the VOD channels and series a lookup outside the sync pipeline covers
//! (`buildVodQuery()`, `buildSeriesQuery()`), resolved here so the editor only sends the job's
//! arguments.

use laravel::db::Condition;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::media::tmdb::ids::Options;
use crate::media::tmdb_sync::lookup_scope;
use crate::models::{Category, Channel, Group, Playlist, Series};
use crate::support::json;

/// `FetchTmdbIds`' scope arguments, as the editor sends them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default)]
    pub vod_playlist_id: Option<i64>,
    #[serde(default)]
    pub series_playlist_id: Option<i64>,
    #[serde(default)]
    pub all_vod_playlists: bool,
    #[serde(default)]
    pub all_series_playlists: bool,
    #[serde(default)]
    pub vod_channel_ids: Option<Vec<Value>>,
    #[serde(default)]
    pub series_ids: Option<Vec<Value>>,
    #[serde(default)]
    pub vod_group_ids: Option<Vec<Value>>,
    #[serde(default)]
    pub series_category_ids: Option<Vec<Value>>,
}

/// A scope resolved for one run: the lookup's options, how many items it covers, and the
/// playlists it touches (`resolveTouchedVodPlaylistIds()`, `resolveTouchedSeriesPlaylistIds()`).
pub struct Resolved {
    pub options: Options,
    pub vod_count: i64,
    pub series_count: i64,
    pub vod_playlist_ids: Vec<i64>,
    pub series_playlist_ids: Vec<i64>,
}

/// An id list as PHP holds it (ints or numeric strings), empty when null.
fn ids(values: &Option<Vec<Value>>) -> Vec<i64> {
    values.iter().flatten().map(json::int).collect()
}

/// `$id ?: null`: PHP's truthiness, which `buildVodQuery()` tests the playlist ids with.
fn truthy(id: Option<i64>) -> Option<i64> {
    id.filter(|id| *id != 0)
}

impl Scope {
    /// `isPlaylistRun()`: one playlist's VOD channels or series, and nothing else.
    fn is_playlist_run(&self) -> bool {
        (self.vod_playlist_id.is_some() != self.series_playlist_id.is_some())
            && !self.all_vod_playlists
            && !self.all_series_playlists
            && ids(&self.vod_channel_ids).is_empty()
            && ids(&self.series_ids).is_empty()
            && ids(&self.vod_group_ids).is_empty()
            && ids(&self.series_category_ids).is_empty()
    }

    /// `buildVodQuery()`'s conditions, or none when the scope names no VOD channels. Channel's
    /// global scope leaves out AIO failover clones.
    async fn vod(&self, user_id: Option<i64>, scope: &str) -> laravel::Result<Option<Condition>> {
        let base = Channel::is_vod.eq(true) & Channel::is_aio_failover_clone.eq(false);
        let user = |condition: Condition| match user_id {
            Some(user_id) => condition & Channel::user_id.eq(user_id),
            None => condition,
        };
        let in_scope =
            |condition: Condition| condition & lookup_scope(scope, Channel::enabled.eq(true), Channel::new.eq(true));
        let groups = ids(&self.vod_group_ids);
        let channels = ids(&self.vod_channel_ids);
        Ok(Some(if let Some(playlist_id) = truthy(self.vod_playlist_id) {
            in_scope(user(base & Channel::playlist_id.eq(playlist_id)))
        } else if self.all_vod_playlists
            && let Some(user_id) = user_id
        {
            // `whereHas('playlist', user_id)`
            let playlists = Playlist::query()
                .filter(Playlist::user_id.eq(user_id))
                .pluck(Playlist::id)
                .await?;
            in_scope(base & Channel::playlist_id.is_in(playlists))
        } else if !groups.is_empty() {
            in_scope(user(base & Channel::group_id.is_in(expand_groups(groups).await?)))
        } else if !channels.is_empty() {
            user(base & Channel::id.is_in(channels))
        } else {
            return Ok(None);
        }))
    }

    /// `buildSeriesQuery()`'s conditions, or none when the scope names no series.
    async fn series(&self, user_id: Option<i64>, scope: &str) -> laravel::Result<Option<Condition>> {
        let user = |condition: Condition| match user_id {
            Some(user_id) => condition & Series::user_id.eq(user_id),
            None => condition,
        };
        let in_scope =
            |condition: Condition| condition & lookup_scope(scope, Series::enabled.eq(true), Series::new.eq(true));
        let categories = ids(&self.series_category_ids);
        let series = ids(&self.series_ids);
        Ok(Some(if let Some(playlist_id) = truthy(self.series_playlist_id) {
            in_scope(user(Series::playlist_id.eq(playlist_id)))
        } else if self.all_series_playlists
            && let Some(user_id) = user_id
        {
            in_scope(Series::user_id.eq(user_id))
        } else if !categories.is_empty() {
            in_scope(user(Series::category_id.is_in(expand_categories(categories).await?)))
        } else if !series.is_empty() {
            user(Series::id.is_in(series))
        } else {
            return Ok(None);
        }))
    }

    /// The lookup's options for this scope (`rustOptions()`): a single playlist's VOD channels or
    /// series as a playlist run, any other scope as the ids it covers.
    pub async fn resolve(&self, mut options: Options) -> laravel::Result<Resolved> {
        let vod = self.vod(options.user_id, &options.lookup_scope).await?;
        let series = self.series(options.user_id, &options.lookup_scope).await?;

        let vod_count = match &vod {
            Some(condition) => Channel::query().filter(condition.clone()).count().await? as i64,
            None => 0,
        };
        let series_count = match &series {
            Some(condition) => Series::query().filter(condition.clone()).count().await? as i64,
            None => 0,
        };

        let vod_playlist_ids = match (truthy(self.vod_playlist_id), &vod) {
            (Some(playlist_id), _) => vec![playlist_id],
            (None, Some(condition)) => {
                let ids: Vec<Option<i64>> = Channel::query()
                    .filter(condition.clone())
                    .distinct()
                    .pluck(Channel::playlist_id)
                    .await?;
                sorted(ids)
            }
            (None, None) => Vec::new(),
        };
        let series_playlist_ids = match (truthy(self.series_playlist_id), &series) {
            (Some(playlist_id), _) => vec![playlist_id],
            (None, Some(condition)) => {
                let ids: Vec<Option<i64>> = Series::query()
                    .filter(condition.clone())
                    .distinct()
                    .pluck(Series::playlist_id)
                    .await?;
                sorted(ids)
            }
            (None, None) => Vec::new(),
        };

        if self.is_playlist_run() {
            options.kind = if self.vod_playlist_id.is_some() {
                "vod"
            } else {
                "series"
            }
            .into();
            options.playlist_id = self.vod_playlist_id.or(self.series_playlist_id).unwrap_or_default();
            options.channel_ids = None;
            options.series_ids = None;
        } else {
            options.channel_ids = Some(match &vod {
                Some(condition) => {
                    Channel::query()
                        .filter(condition.clone())
                        .order_by(Channel::id)
                        .pluck(Channel::id)
                        .await?
                }
                None => Vec::new(),
            });
            options.series_ids = Some(match &series {
                Some(condition) => {
                    Series::query()
                        .filter(condition.clone())
                        .order_by(Series::id)
                        .pluck(Series::id)
                        .await?
                }
                None => Vec::new(),
            });
        }

        Ok(Resolved {
            options,
            vod_count,
            series_count,
            vod_playlist_ids,
            series_playlist_ids,
        })
    }
}

/// The distinct playlist ids of a scope, in order.
fn sorted(ids: Vec<Option<i64>>) -> Vec<i64> {
    let mut ids: Vec<i64> = ids.into_iter().flatten().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// `expandMergedIds(Group::class, $ids)`: the groups and their merged children (not deleted).
async fn expand_groups(mut ids: Vec<i64>) -> laravel::Result<Vec<i64>> {
    let children = Group::query()
        .filter(Group::parent_id.is_in(ids.clone()) & Group::deleted_at.is_null())
        .pluck(Group::id)
        .await?;
    ids.extend(children);
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// `expandMergedIds(Category::class, $ids)`: the categories and their merged children.
async fn expand_categories(mut ids: Vec<i64>) -> laravel::Result<Vec<i64>> {
    let children = Category::query()
        .filter(Category::parent_id.is_in(ids.clone()))
        .pluck(Category::id)
        .await?;
    ids.extend(children);
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}
