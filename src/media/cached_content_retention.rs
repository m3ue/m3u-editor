//! `cache:cleanup` (daily at 03:00) and `cache:cleanup-orphans` (03:30):
//! `CachedContentRetentionService`, `ArrCacheCleanupService` and the orphan sweep.
//!
//! A cached file is stale once the channel or episode it was downloaded for no longer exists,
//! or its playlist was deleted; only playlists whose effective retention mode is `automatic`
//! are swept. Dynamic-group files leave their group's scope and go after the rule's keep days,
//! prefetched ones after the playlist's keep days without playback, and Radarr titles a group
//! auto-cached leave Radarr once no group holds them. Active downloads are never touched.

use std::collections::HashSet;

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};

use super::arr::Arr;
use super::cached_content_dispatch::{
    self as dispatch, ArrCacheMovie, CacheSettings, Group, MANAGED_BY_GROUP, MANAGED_BY_PREFETCH, Member,
};
use crate::models::ArrIntegration;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, storage};

/// What `cache:cleanup` did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Cleanup {
    pub released_group_files: u64,
    pub released_prefetched_files: u64,
    pub removed_movies: usize,
    pub deleted: u64,
}

/// `CacheContentCleanupCommand::handle()` without `--dry-run`.
pub async fn cleanup() -> laravel::Result<Cleanup> {
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::to_second(app_time::now(&timezone));
    // Group retention first: its evictions remove rows the sweep below shouldn't process
    let released_group_files = release_dynamic_group_caches(now).await?;
    let released_prefetched_files = release_playback_prefetch_caches(now).await?;
    let removed_movies = sweep_arr_movies(now).await?;
    let stale = evaluate().await?;
    let deleted = delete_ids(&stale).await?;
    Ok(Cleanup {
        released_group_files,
        released_prefetched_files,
        removed_movies,
        deleted,
    })
}

/// `cache:cleanup-orphans --days=7`: rows that never got a file, aren't downloading or tracked
/// by an Arr, and haven't changed in `days` days. Returns how many it deleted.
pub async fn cleanup_orphans(days: i64) -> laravel::Result<u64> {
    db::table("cached_content_files")
        .filter(orphans(days).await?)
        .delete()
        .await
}

/// How many rows `cleanup_orphans(days)` would delete (`--dry-run`).
pub async fn count_orphans(days: i64) -> laravel::Result<u64> {
    db::table("cached_content_files")
        .filter(orphans(days).await?)
        .count()
        .await
}

async fn orphans(days: i64) -> laravel::Result<db::Condition> {
    let timezone = GeneralSettings::load().await?.timezone();
    let cutoff = app_time::now(&timezone) - (days.max(1) * 24).hours();
    Ok(col("file_path").is_null()
        & col("status").ne("downloading")
        & col("source").ne("arr")
        & col("updated_at").lt(cutoff))
}

/// How many finished files `cleanup()` would delete (`cache:cleanup --dry-run`), before the
/// dynamic group, prefetch and Radarr retention it runs first.
pub async fn count_cleanup() -> laravel::Result<usize> {
    Ok(evaluate().await?.len())
}

fn finished() -> db::Condition {
    col("cached_content_files.status").is_in(["completed", "failed"])
}

/// `evaluate()`: every finished file whose playlist is gone, or whose channel or episode is
/// gone in a playlist with automatic retention.
async fn evaluate() -> laravel::Result<Vec<i64>> {
    let missing = |morph: &str, table: &str| {
        col("cacheable_type").eq(morph)
            & !db::exists(
                db::table(table)
                    .select(["id"])
                    .filter(col(format!("{table}.id")).eq(col("cached_content_files.cacheable_id"))),
            )
    };
    db::table("cached_content_files")
        .filter(
            finished()
                & (col("playlist_id").is_null() | col("playlist_id").is_in(automatic_playlists().await?))
                & (col("playlist_id").is_null()
                    | missing("App\\Models\\Channel", "channels")
                    | missing("App\\Models\\Episode", "episodes")),
        )
        .order_by(col("id").asc())
        .pluck("id")
        .await
}

/// `automaticPlaylistIdsQuery()`: playlists whose effective retention mode is `automatic`
/// (`Playlist::effectiveCacheRetentionMode()`).
async fn automatic_playlists() -> laravel::Result<db::Builder> {
    let global = GeneralSettings::load()
        .await?
        .string("cache_retention_mode")
        .filter(|mode| !mode.is_empty())
        .unwrap_or_else(|| "automatic".into());
    let query = db::table("playlists").select(["id"]);
    Ok(if global == "automatic" {
        query.filter(
            col("cache_retention_mode").is_null()
                | col("cache_retention_mode").eq("")
                | col("cache_retention_mode").eq("automatic"),
        )
    } else {
        query.filter(col("cache_retention_mode").eq("automatic"))
    })
}

/// `deleteIds()`: each file and its row, unless it was queued again since.
async fn delete_ids(ids: &[i64]) -> laravel::Result<u64> {
    let mut deleted = 0;
    for chunk in ids.chunks(500) {
        let rows: Vec<(i64, Option<String>, Option<String>)> = db::table("cached_content_files")
            .select(["id", "disk", "file_path"])
            .filter(col("id").is_in(chunk) & col("status").is_not_in(["pending", "downloading"]))
            .get()
            .await?;
        for (id, disk, file_path) in rows {
            // `deleteStoredFile()`
            if let Some(path) = file_path.filter(|path| !path.is_empty())
                && let Some(root) =
                    storage::disk_root(disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache"))
            {
                let _ = std::fs::remove_file(root.join(path));
            }
            deleted += db::table("cached_content_files")
                .filter(col("id").eq(id))
                .delete()
                .await?;
        }
    }
    if deleted > 0 {
        tracing::info!("CachedContentRetention: deleted {deleted} cached files.");
    }
    Ok(deleted)
}

fn links(group_id: i64) -> db::Builder {
    db::table("cached_content_file_dynamic_groups").filter(col("dynamic_group_id").eq(group_id))
}

/// `releaseDynamicGroupCaches()`: links that left their group's scope dropped, then unlinked
/// after the rule's keep days, then the group files no group links any more deleted.
async fn release_dynamic_group_caches(now: Timestamp) -> laravel::Result<u64> {
    let groups = Group::query()
        .filter(db::exists(
            db::table("cached_content_file_dynamic_groups")
                .select(["id"])
                .filter(col("cached_content_file_dynamic_groups.dynamic_group_id").eq(col("dynamic_groups.id"))),
        ))
        .order_by(Group::id.asc())
        .get()
        .await?;
    for group in &groups {
        release_group_links(group, now).await?;
    }
    let unlinked: Vec<i64> = db::table("cached_content_files")
        .filter(
            col("managed_by").eq(MANAGED_BY_GROUP)
                & finished()
                & !db::exists(db::table("cached_content_file_dynamic_groups").select(["id"]).filter(
                    col("cached_content_file_dynamic_groups.cached_content_file_id").eq(col("cached_content_files.id")),
                )),
        )
        .pluck("id")
        .await?;
    delete_ids(&unlinked).await
}

/// `releaseGroupLinks()`: a file is in scope while its channel, or its episode's series, is
/// one of the group's cache members (episodes in the latest season). A group whose rule is
/// gone holds its files a day, so a renamed rule's group can link them again first.
async fn release_group_links(group: &Group, now: Timestamp) -> laravel::Result<()> {
    let settings = CacheSettings::of(group).await?;
    let dropped = Values::new().set("dropped_at", now);
    match &settings {
        Some(settings) if settings.enabled => {
            let in_scope: Vec<i64> = if group.kind == "series" {
                let mut ids = Vec::new();
                for series in dispatch::member_series(group.id, settings.max_items).await? {
                    ids.extend(
                        dispatch::latest_season(series.id)
                            .await?
                            .iter()
                            .map(|episode| episode.row.id),
                    );
                }
                ids
            } else {
                dispatch::member_channels(group.id, settings.max_items)
                    .await?
                    .iter()
                    .map(|channel| channel.row.id)
                    .collect()
            };
            links(group.id)
                .filter(
                    col("dropped_at").is_null()
                        & db::exists(
                            db::table("cached_content_files").select(["id"]).filter(
                                col("cached_content_files.id")
                                    .eq(col("cached_content_file_dynamic_groups.cached_content_file_id"))
                                    & col("cached_content_files.cacheable_id").is_not_in(&in_scope),
                            ),
                        ),
                )
                .update(dropped)
                .await?;
        }
        _ => {
            links(group.id)
                .filter(col("dropped_at").is_null())
                .update(dropped)
                .await?;
        }
    }
    let keep_days = settings.map_or(1, |settings| settings.keep_days);
    links(group.id)
        .filter(col("dropped_at").le(now - (keep_days * 24).hours()))
        .delete()
        .await?;
    Ok(())
}

/// `releasePlaybackPrefetchCaches()`: prefetched files that went the playlist's
/// `cache_prefetch_keep_days` without a cache hit (or since they finished, if never played).
async fn release_playback_prefetch_caches(now: Timestamp) -> laravel::Result<u64> {
    let prefetched =
        || db::table("cached_content_files").filter(col("managed_by").eq(MANAGED_BY_PREFETCH) & finished());
    let playlists: Vec<(i64, i16)> = db::table("playlists")
        .select(["id", "cache_prefetch_keep_days"])
        .filter(col("id").is_in(prefetched().select(["playlist_id"])))
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut deleted = 0;
    for (playlist_id, keep_days) in playlists {
        let cutoff = now - (i64::from(keep_days).max(1) * 24).hours();
        let ids: Vec<i64> = prefetched()
            .filter(
                col("playlist_id").eq(playlist_id)
                    & (col("last_played_at").lt(cutoff)
                        | (col("last_played_at").is_null() & col("updated_at").lt(cutoff))),
            )
            .pluck("id")
            .await?;
        deleted += delete_ids(&ids).await?;
    }
    Ok(deleted)
}

/// `ArrCacheCleanupService::sweep()`: for each Radarr with "Remove after leaving dynamic
/// groups" on (and caching), the tracked movies no cache-enabled group of the owner holds
/// removed once they've been out for the longest keep days (at least one). Returns how many.
async fn sweep_arr_movies(now: Timestamp) -> laravel::Result<usize> {
    let integrations = ArrIntegration::query()
        .filter(
            ArrIntegration::enabled.eq(true)
                & ArrIntegration::cache_enabled.eq(true)
                & ArrIntegration::cache_cleanup.eq(true)
                & ArrIntegration::id.is_in(db::table("arr_cache_movies").select(["arr_integration_id"])),
        )
        .order_by(ArrIntegration::id.asc())
        .get()
        .await?;
    let mut removed = 0;
    for integration in &integrations {
        removed += sweep_integration(integration, now).await?;
    }
    Ok(removed)
}

async fn sweep_integration(integration: &ArrIntegration, now: Timestamp) -> laravel::Result<usize> {
    let (held, keep_days) = owner_scope(integration.user_id.unwrap_or_default()).await?;
    let remove_left_before = now - (keep_days.max(1) * 24).hours();
    let radarr = Arr::make(integration)?;
    let tracked = ArrCacheMovie::query()
        .filter(ArrCacheMovie::arr_integration_id.eq(integration.id))
        .order_by(ArrCacheMovie::id.asc())
        .get()
        .await?;
    let movie = |id: i64| db::table("arr_cache_movies").filter(col("id").eq(id));
    let mut removed = 0;
    for tracked in tracked {
        if held.contains(&i64::from(tracked.tmdb_id)) {
            movie(tracked.id)
                .update(Values::new().set("left_at", None::<Timestamp>).set("updated_at", now))
                .await?;
            continue;
        }
        let Some(left_at) = tracked.left_at else {
            movie(tracked.id)
                .update(Values::new().set("left_at", now).set("updated_at", now))
                .await?;
            continue;
        };
        if left_at > remove_left_before {
            continue;
        }
        let library = match radarr.fetch_movie(i64::from(tracked.arr_movie_id)).await {
            Ok(library) => library,
            // Unreachable Radarr: try again next run
            Err(error) => {
                tracing::warn!(
                    integration_id = integration.id,
                    "ArrCacheCleanup: Radarr unavailable, skipping cleanup: {error}"
                );
                break;
            }
        };
        let library_tmdb_id = library
            .as_ref()
            .and_then(|movie| movie.get("tmdbId"))
            .map_or(0, crate::support::json::int);
        // Gone from Radarr, or the id now belongs to another movie
        if library_tmdb_id == i64::from(tracked.tmdb_id) {
            if !radarr.delete_movie(i64::from(tracked.arr_movie_id)).await {
                // Kept; the next run tries again
                continue;
            }
            removed += 1;
        }
        movie(tracked.id).delete().await?;
    }
    if removed > 0 {
        tracing::info!(
            integration_id = integration.id,
            "ArrCacheCleanup: removed {removed} movies from Radarr."
        );
    }
    Ok(removed)
}

/// `ownerScope()`: the TMDB ids the user's cache-enabled movie groups hold, and the longest
/// keep days among those rules (Never expire rules keep their movies, so theirs don't count).
async fn owner_scope(user_id: i64) -> laravel::Result<(HashSet<i64>, i64)> {
    let groups = Group::query()
        .filter(col("user_id").eq(user_id) & col("type").eq("vod"))
        .order_by(Group::id.asc())
        .get()
        .await?;
    let mut held = HashSet::new();
    let mut keep_days = 0;
    for group in &groups {
        let Some(settings) = CacheSettings::of(group).await?.filter(|settings| settings.enabled) else {
            continue;
        };
        if !settings.never_expire {
            keep_days = keep_days.max(settings.keep_days);
        }
        for channel in dispatch::member_channels(group.id, settings.max_items).await? {
            let tmdb_id = Member::movie_tmdb_id(&channel);
            if tmdb_id > 0 {
                held.insert(tmdb_id);
            }
        }
    }
    Ok((held, keep_days))
}
