//! What deleting a `DvrRecording` does beyond its row (the model's `deleting` hook): the
//! recording's file and comskip sidecars removed from its setting's disk, the VOD channel and
//! episode made from it deleted (with an emptied series or season), then the library
//! directories it left empty pruned.

use laravel::db::{self, col};
use laravel::storage::{self, Disk};
use laravel::stream::TryStreamExt;

use crate::models::{Channel, ChannelFailover, DvrRecording, DvrSetting, Episode, EpisodeFailover, Season, Series};
use crate::playlist::output::channels::SERIES_MORPH;

/// The Spatie tags morph of the editor's `Channel` model.
const CHANNEL_MORPH: &str = "App\\Models\\Channel";

/// `config('dvr.storage_disk')`: `DVR_STORAGE_DISK`, else `dvr`.
pub fn default_disk() -> String {
    crate::config::editor()
        .dvr_storage_disk
        .filter(|disk| !disk.is_empty())
        .unwrap_or_else(|| "dvr".into())
}

/// `resolveStorageDisk()`: the setting's disk, else the default.
pub fn resolve_disk(storage_disk: Option<&str>) -> String {
    storage_disk
        .filter(|disk| !disk.is_empty() && *disk != "0")
        .map_or_else(default_disk, str::to_string)
}

/// A recording whose row was just deleted, with the library items made from it.
#[derive(Clone, Debug)]
pub struct Deleted {
    pub recording_id: i64,
    pub dvr_setting_id: i64,
    pub file_path: Option<String>,
    pub vod_channel_id: Option<i64>,
    pub vod_episode_id: Option<i64>,
}

/// `deleteRecordedFiles()`, `deleteLibraryItems()` then `pruneRecordedDirs()`. Each step's
/// failure is logged, as in the hook, so the others still run.
pub async fn cleanup(deleted: &Deleted) -> laravel::Result<()> {
    let storage_disk = DvrSetting::query()
        .filter(DvrSetting::id.eq(deleted.dvr_setting_id))
        .value(DvrSetting::storage_disk)
        .await?;
    let file_path = deleted
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty() && *path != "0");
    let disk = resolve_disk(storage_disk.as_deref());

    if let Some(file_path) = file_path {
        if file_is_shared(deleted.recording_id, file_path, &disk).await? {
            tracing::info!(
                recording_id = deleted.recording_id,
                "DvrRecording deleting hook: keeping {file_path}, another recording still uses it"
            );
        } else if let Err(error) = delete_files(&disk, file_path).await {
            tracing::warn!(
                recording_id = deleted.recording_id,
                "DvrRecording deleting hook: could not delete file {file_path}: {error}"
            );
        }
    }

    if let Err(error) = delete_library_items(deleted.vod_channel_id, deleted.vod_episode_id).await {
        tracing::warn!(
            recording_id = deleted.recording_id,
            "DvrRecording deleting hook: could not cascade-delete VOD channel/episode: {error}"
        );
    }

    if let Some(file_path) = file_path
        && let Err(error) = prune_empty_parent_dirs(&disk, file_path, "library").await
    {
        tracing::warn!("DvrRecording: pruneEmptyParentDirs failed for {file_path}: {error}");
    }
    Ok(())
}

/// `fileIsSharedWithOtherRecordings()`: another live recording on the same disk points at
/// the file.
async fn file_is_shared(recording_id: i64, file_path: &str, disk: &str) -> laravel::Result<bool> {
    let setting_ids = DvrRecording::query()
        .filter(
            DvrRecording::file_path.eq(file_path)
                & DvrRecording::id.ne(recording_id)
                & DvrRecording::status.is_not_in(["failed", "cancelled"]),
        )
        .pluck(DvrRecording::dvr_setting_id)
        .await?;
    for setting_id in setting_ids {
        let other = DvrSetting::query()
            .filter(DvrSetting::id.eq(setting_id))
            .value(DvrSetting::storage_disk)
            .await?;
        if resolve_disk(other.as_deref()) == disk {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The file and its `.edl`, `.txt` and `.logo.txt` sidecars, where they exist.
async fn delete_files(disk: &str, file_path: &str) -> laravel::Result<()> {
    let disk = storage::disk(disk)?;
    if disk.exists(file_path).await? {
        disk.delete(file_path).await?;
    }
    // `preg_replace('/\.[^.]+$/', '', $path)`: the last extension off
    let base = match file_path.rfind('.') {
        Some(dot) if !file_path[dot + 1..].is_empty() => &file_path[..dot],
        _ => file_path,
    };
    for extension in [".edl", ".txt", ".logo.txt"] {
        let sidecar = format!("{base}{extension}");
        if disk.exists(&sidecar).await? {
            disk.delete(&sidecar).await?;
        }
    }
    Ok(())
}

/// `deleteLibraryItems()`: in one transaction, the VOD channel, then the episode and its
/// series (when it has no episodes left) or season (when that has none left). The deleting
/// hooks' AIOStreams failover clones and Spatie tag detaches come along.
async fn delete_library_items(vod_channel_id: Option<i64>, vod_episode_id: Option<i64>) -> laravel::Result<()> {
    db::transaction(async |_| {
        if let Some(channel_id) = vod_channel_id {
            delete_channel(channel_id).await?;
        }
        if let Some(episode_id) = vod_episode_id {
            delete_episode(episode_id).await?;
        }
        Ok(())
    })
    .await
}

/// `$vodChannel->delete()` with `ChannelObserver::deleting()` and `HasTags`.
async fn delete_channel(channel_id: i64) -> laravel::Result<()> {
    let Some(channel) = Channel::query().filter(Channel::id.eq(channel_id)).first().await? else {
        return Ok(());
    };
    if channel.is_custom == Some(true) && channel.aio_integration_id.is_some() && !channel.is_aio_failover_clone {
        let clones = ChannelFailover::query()
            .filter(ChannelFailover::channel_id.eq(channel_id))
            .select_column(ChannelFailover::channel_failover_id);
        Channel::query()
            .filter(Channel::id.is_in(clones) & Channel::is_aio_failover_clone.eq(true))
            .delete()
            .await?;
    }
    Channel::query().filter(Channel::id.eq(channel_id)).delete().await?;
    detach_tags(CHANNEL_MORPH, channel_id).await
}

/// `$vodEpisode->delete()` with its `deleting` hook, then the emptied series or season.
async fn delete_episode(episode_id: i64) -> laravel::Result<()> {
    let Some(episode) = Episode::query().filter(Episode::id.eq(episode_id)).first().await? else {
        return Ok(());
    };
    if episode.is_custom
        && episode.aio_item_id.as_deref().is_some_and(|id| !id.is_empty())
        && !episode.is_aio_failover_clone
    {
        let clones = EpisodeFailover::query()
            .filter(EpisodeFailover::episode_id.eq(episode_id))
            .select_column(EpisodeFailover::episode_failover_id);
        Episode::query()
            .filter(Episode::id.is_in(clones) & Episode::is_aio_failover_clone.eq(true))
            .delete()
            .await?;
    }
    Episode::query().filter(Episode::id.eq(episode_id)).delete().await?;

    // `Episode::where(...)` carries the clone scope, so a series left with only clones is empty
    let series_has_episodes = Episode::query()
        .filter(Episode::series_id.eq(episode.series_id) & Episode::is_aio_failover_clone.eq(false))
        .exists()
        .await?;
    if !series_has_episodes {
        if let Some(series_id) = episode.series_id {
            Series::query().filter(Series::id.eq(series_id)).delete().await?;
            detach_tags(SERIES_MORPH, series_id).await?;
        }
        return Ok(());
    }
    let season_has_episodes = Episode::query()
        .filter(Episode::season_id.eq(episode.season_id) & Episode::is_aio_failover_clone.eq(false))
        .exists()
        .await?;
    if !season_has_episodes {
        Season::query()
            .filter(Season::id.eq(episode.season_id))
            .delete()
            .await?;
    }
    Ok(())
}

/// `HasTags`' `deleted` hook: the model's tag links removed (`taggables` is a pivot with no
/// model of its own).
async fn detach_tags(morph: &str, id: i64) -> laravel::Result<()> {
    db::table("taggables")
        .filter(col("taggable_type").eq(morph) & col("taggable_id").eq(id))
        .delete()
        .await?;
    Ok(())
}

/// `pruneEmptyParentDirs()`: from the file's directory up to (not including) `stop_at`, each
/// directory removed while it is empty.
async fn prune_empty_parent_dirs(disk: &str, relative_path: &str, stop_at: &str) -> laravel::Result<()> {
    let disk: Disk = storage::disk(disk)?;
    let stop_at = stop_at.trim_matches('/');
    let mut dir = parent(relative_path);
    while !dir.is_empty() && dir != "." && dir != stop_at {
        if !disk.directory_exists(&dir).await? {
            break;
        }
        let files: Vec<String> = disk.files(&dir).try_collect().await?;
        let directories: Vec<String> = disk.directories(&dir).try_collect().await?;
        if !files.is_empty() || !directories.is_empty() {
            break;
        }
        disk.delete_directory(&dir).await?;
        let up = parent(&dir);
        if up == dir {
            break;
        }
        dir = up;
    }
    Ok(())
}

/// `trim(dirname($path), '/')`.
fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(slash) => trimmed[..slash].trim_matches('/').to_string(),
        None => ".".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_up_like_dirname() {
        assert_eq!(parent("library/2024/Show/a.ts"), "library/2024/Show");
        assert_eq!(parent("library/2024"), "library");
        assert_eq!(parent("library"), ".");
        assert_eq!(parent("/library/a.ts"), "library");
    }
}
