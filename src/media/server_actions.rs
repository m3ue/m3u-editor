//! What the media servers' sync, reset and flush actions do (`App\Panel\MediaServers\...`),
//! shared by the UI and the panel API.

use laravel::db::{Builder, Values};
use laravel::time::Timestamp;

use crate::jobs::StartMediaServerSync;
use crate::models::{Category, Channel, Episode, Group, MediaServerIntegration, Season, Series};

/// `$model->update([...])`: only the columns whose value changes are written, and
/// `updated_at` is touched only when one does.
#[derive(Default)]
struct Changes {
    values: Values,
    dirty: bool,
}

impl Changes {
    fn set_if(mut self, changed: bool, column: &str, value: impl laravel::db::IntoExpr) -> Self {
        if changed {
            self.values = self.values.set(column, value);
            self.dirty = true;
        }
        self
    }

    fn status(self, current: &str, status: &str) -> Self {
        self.set_if(current != status, "status", status.to_owned())
    }

    async fn save(self, id: i64, now: Timestamp) -> laravel::Result<()> {
        if self.dirty {
            by_id(id).update_values(self.values.set("updated_at", now)).await?;
        }
        Ok(())
    }
}

fn by_id(id: i64) -> Builder<MediaServerIntegration> {
    MediaServerIntegration::query().filter(MediaServerIntegration::id.eq(id))
}

/// `ResetMediaServers::IDLE`: status idle, the progress and totals back to 0.
fn idle(integration: &MediaServerIntegration) -> Changes {
    Changes::default()
        .status(&integration.status, "idle")
        .set_if(integration.progress != 0, "progress", 0)
        .set_if(integration.movie_progress != 0, "movie_progress", 0)
        .set_if(integration.series_progress != 0, "series_progress", 0)
        .set_if(integration.total_movies != 0, "total_movies", 0)
        .set_if(integration.total_series != 0, "total_series", 0)
}

/// `SyncMediaServers`: marked processing with its progress back at 0, then synced.
pub async fn sync(integration: &MediaServerIntegration, now: Timestamp) -> laravel::Result<()> {
    Changes::default()
        .status(&integration.status, "processing")
        .set_if(integration.progress != 0, "progress", 0)
        .set_if(integration.movie_progress != 0, "movie_progress", 0)
        .set_if(integration.series_progress != 0, "series_progress", 0)
        .save(integration.id, now)
        .await?;
    StartMediaServerSync {
        integration_id: integration.id,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `ResetMediaServers`: back to idle so it can be synced again.
pub async fn reset(integration: &MediaServerIntegration, now: Timestamp) -> laravel::Result<()> {
    idle(integration).save(integration.id, now).await
}

/// `FlushMediaServerLibraries`: the playlist's library goes, with its channels and groups that
/// aren't custom, then a fresh sync.
pub async fn flush(integration: &MediaServerIntegration, now: Timestamp) -> laravel::Result<()> {
    if let Some(playlist) = integration.playlist_id {
        Episode::query()
            .filter(Episode::playlist_id.eq(playlist))
            .delete()
            .await?;
        Season::query()
            .filter(Season::playlist_id.eq(playlist))
            .delete()
            .await?;
        Series::query()
            .filter(Series::playlist_id.eq(playlist))
            .delete()
            .await?;
        Category::query()
            .filter(Category::playlist_id.eq(playlist))
            .delete()
            .await?;
        Channel::query()
            .filter(Channel::playlist_id.eq(playlist) & Channel::is_custom.eq(false))
            .delete()
            .await?;
        // `Group` soft-deletes: Eloquent's query `delete()` stamps `deleted_at` (and
        // `updated_at`) on the rows not already trashed
        Group::query()
            .filter(Group::playlist_id.eq(playlist) & Group::custom.eq(false) & Group::deleted_at.is_null())
            .update_values(Values::default().set("deleted_at", now).set("updated_at", now))
            .await?;
    }
    idle(integration)
        .set_if(
            integration.sync_stats.is_some(),
            "sync_stats",
            laravel::db::raw!("null"),
        )
        .save(integration.id, now)
        .await?;
    // `SyncMediaServer::dispatch()`: the sync job skips it while one of the integration runs
    StartMediaServerSync {
        integration_id: integration.id,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// What [`cleanup_duplicate_series`] did.
#[derive(Debug, Default, PartialEq)]
pub struct CleanupStats {
    pub duplicates: usize,
    pub deleted: usize,
    pub merged_episodes: usize,
    pub merged_seasons: usize,
}

/// A series sharing its `metadata.media_server_id` with another.
struct Entry {
    series: Series,
    has_crc_format: bool,
    episode_count: i64,
}

/// The episodes Eloquent lists (`ExcludeAioFailoverClonesScope`).
fn listed_episodes(series_id: i64) -> Builder<Episode> {
    Episode::query().filter(Episode::series_id.eq(series_id) & Episode::is_aio_failover_clone.eq(false))
}

/// `$series->metadata['media_server_id']` as PHP's array key, when it's truthy.
fn media_server_id(series: &Series) -> Option<String> {
    let value = series.metadata.as_ref()?.get("media_server_id")?;
    let key = match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::Bool(true) => "1".to_owned(),
        _ => return None,
    };
    (!key.is_empty() && key != "0").then_some(key)
}

/// `MediaServerIntegrationResource::cleanupDuplicateSeries()`: series the sync made twice (once
/// by the raw media server id, once by its CRC) merge into one, keeping the CRC one (else the
/// one with the most episodes), whose seasons take the others' episodes.
pub async fn cleanup_duplicate_series(
    integration: &MediaServerIntegration,
    now: Timestamp,
) -> laravel::Result<CleanupStats> {
    let mut stats = CleanupStats::default();
    let Some(playlist_id) = integration.playlist_id else {
        return Ok(stats);
    };
    let mut by_media_server_id: Vec<(String, Vec<Entry>)> = Vec::new();
    let candidates = Series::query()
        .filter(Series::playlist_id.eq(playlist_id))
        // `whereNotNull('metadata->media_server_id')`: raw, as the builder doesn't read a JSON key
        .filter(laravel::db::raw!("(metadata::jsonb->>'media_server_id') IS NOT NULL"))
        .order_by(Series::id.asc())
        .get()
        .await?;
    for series in candidates {
        let Some(key) = media_server_id(&series) else {
            continue;
        };
        let expected = i64::from(crate::support::hash::crc32(
            format!("media-server-{}-{key}", integration.id).as_bytes(),
        ));
        let entry = Entry {
            has_crc_format: series.source_series_id == Some(expected),
            episode_count: listed_episodes(series.id).count().await? as i64,
            series,
        };
        match by_media_server_id.iter_mut().find(|(id, _)| *id == key) {
            Some((_, entries)) => entries.push(entry),
            None => by_media_server_id.push((key, vec![entry])),
        }
    }

    for (_, entries) in by_media_server_id {
        if entries.len() < 2 {
            continue;
        }
        stats.duplicates += 1;
        // The keeper: a CRC one, the one with more episodes among them
        let mut keeper: Option<Entry> = None;
        let mut doomed = Vec::new();
        for entry in entries {
            if entry.has_crc_format
                && keeper
                    .as_ref()
                    .is_none_or(|kept| entry.episode_count > kept.episode_count)
            {
                if let Some(kept) = keeper.replace(entry) {
                    doomed.push(kept);
                }
            } else {
                doomed.push(entry);
            }
        }
        let keeper = match keeper {
            Some(keeper) => keeper.series,
            None => {
                // Else the one with the most episodes (a stable sort, as PHP 8's `usort`)
                doomed.sort_by_key(|entry| std::cmp::Reverse(entry.episode_count));
                doomed.remove(0).series
            }
        };
        for old in doomed.into_iter().map(|entry| entry.series) {
            let (seasons, episodes) =
                laravel::db::transaction(async |_| merge_series(&old, &keeper, now).await).await?;
            stats.merged_seasons += seasons;
            stats.merged_episodes += episodes;
            stats.deleted += 1;
        }
    }
    Ok(stats)
}

/// One duplicate's seasons and episodes move to the keeper, then it goes.
async fn merge_series(old: &Series, keeper: &Series, now: Timestamp) -> laravel::Result<(usize, usize)> {
    // `keyBy('season_number')`: the last of a number wins
    let mut keeper_seasons = std::collections::HashMap::new();
    for season in Season::query()
        .filter(Season::series_id.eq(keeper.id))
        .order_by(Season::id.asc())
        .get()
        .await?
    {
        keeper_seasons.insert(season.season_number, season.id);
    }
    let mut season_map = std::collections::HashMap::new();
    let mut moved_seasons = 0;
    for season in Season::query()
        .filter(Season::series_id.eq(old.id))
        .order_by(Season::id.asc())
        .get()
        .await?
    {
        match keeper_seasons.get(&season.season_number) {
            Some(&kept) => {
                season_map.insert(season.id, kept);
            }
            None => {
                Season::query()
                    .filter(Season::id.eq(season.id))
                    .update_values(Values::new().set("series_id", keeper.id).set("updated_at", now))
                    .await?;
                season_map.insert(season.id, season.id);
                moved_seasons += 1;
            }
        }
    }
    let mut moved_episodes = 0;
    for episode in listed_episodes(old.id).order_by(Episode::id.asc()).get().await? {
        let season = season_map.get(&episode.season_id).copied().unwrap_or(episode.season_id);
        Episode::query()
            .filter(Episode::id.eq(episode.id))
            .update_values(
                Values::new()
                    .set("series_id", keeper.id)
                    .set("season_id", season)
                    .set("updated_at", now),
            )
            .await?;
        moved_episodes += 1;
    }
    Season::query().filter(Season::series_id.eq(old.id)).delete().await?;
    Series::query().filter(Series::id.eq(old.id)).delete().await?;
    Ok((moved_seasons, moved_episodes))
}
