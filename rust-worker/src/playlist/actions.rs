//! A playlist's actions (`App\Panel\Playlists\...`), on a playlist the caller has already
//! authorized: Sources' buttons and the panel API both run them. `now` is the request's
//! `freshTimestamp()`, as a `timestamp(0)` column stores it.

use laravel::db::{self, Values, col};
use laravel::model::update;
use laravel::time::Timestamp;
use serde_json::json;

use crate::jobs::{DuplicatePlaylist, ProcessSeriesMetadata, ProcessVodMetadata, StartMediaServerSync};
use crate::models::{MediaServerIntegration, Playlist, Series, SyncRun};
use crate::playlist::duplicate::Options as DuplicateOptions;
use crate::playlist::sync_pipeline::{self, Started};
use crate::playlist::sync_reset;
use crate::support::settings::GeneralSettings;

/// `ProcessPlaylists::MEDIA_SERVER_SOURCES`.
pub const MEDIA_SERVER_SOURCES: [&str; 4] = ["emby", "jellyfin", "plex", "aiostreams"];

/// What "Sync and Process" started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processing {
    /// The playlist's import.
    Import,
    /// Its media server's sync.
    MediaServer,
}

/// `SyncPipelineService::cancelActiveRuns()`: the reset is recorded (so queued work stops),
/// and the playlist's running sync runs are cancelled.
async fn cancel_active_runs(playlist_id: i64, now: Timestamp) -> laravel::Result<()> {
    sync_reset::record_reset("Playlist", playlist_id).await?;
    update!(SyncRun::query().filter(col("playlist_id").eq(playlist_id) & col("status").eq("running")) {
        status: "cancelled".to_owned(),
        finished_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// The processing flags, all off. The array cast never finds them equal to what's stored
/// (jsonb orders keys by length), so Eloquent always writes them and touches `updated_at`.
fn idle() -> serde_json::Value {
    json!({"live_processing": false, "vod_processing": false, "series_processing": false})
}

/// "Reset status" (`ResetPlaylists`).
pub async fn reset(playlist: &Playlist, now: Timestamp) -> laravel::Result<()> {
    cancel_active_runs(playlist.id, now).await?;
    update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
        status: "pending".to_owned(),
        processing: Some(idle()),
        progress: 0.0,
        series_progress: 0.0,
        vod_progress: 0.0,
        channels: 0,
        synced: None,
        errors: None,
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// "Reset Processing State" (`ResetPlaylistProcessing`).
pub async fn reset_processing(playlist: &Playlist, now: Timestamp) -> laravel::Result<()> {
    cancel_active_runs(playlist.id, now).await?;
    update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
        processing: Some(idle()),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// `$playlist->update([...])` of the columns that changed (`status` to processing, each
/// listed progress column and `resync_attempt` to 0), touching `updated_at` only then. An
/// uncast progress column compares as PHP's float text, so only 0 is unchanged.
async fn start_processing(
    playlist: &Playlist,
    progress_columns: &[&str],
    resync_attempt: Option<i16>,
    now: Timestamp,
) -> laravel::Result<()> {
    let mut values = Values::new();
    let mut dirty = false;
    if playlist.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    for column in progress_columns {
        let current = match *column {
            "progress" => playlist.progress,
            "vod_progress" => playlist.vod_progress,
            _ => playlist.series_progress,
        };
        if current != 0.0 {
            values = values.set(*column, 0.0);
            dirty = true;
        }
    }
    if resync_attempt.is_some_and(|attempt| attempt != 0) {
        values = values.set("resync_attempt", 0);
        dirty = true;
    }
    if dirty {
        Playlist::query()
            .filter(Playlist::id.eq(playlist.id))
            .update_values(values.set("updated_at", now))
            .await?;
    }
    Ok(())
}

/// "Sync and Process" (`ProcessPlaylists`): a media server playlist's library sync, else the
/// playlist's import.
pub async fn process(playlist: &Playlist, now: Timestamp) -> laravel::Result<Processing> {
    let (source_type, resync_attempt) = db::table("playlists")
        .select(["source_type", "resync_attempt"])
        .filter(col("id").eq(playlist.id))
        .first::<(Option<String>, i16)>()
        .await?
        .unwrap_or((None, 0));
    if source_type
        .as_deref()
        .is_some_and(|source| MEDIA_SERVER_SOURCES.contains(&source))
    {
        let integration = MediaServerIntegration::query()
            .filter(col("playlist_id").eq(playlist.id))
            .first()
            .await?;
        if let Some(integration) = integration {
            StartMediaServerSync {
                integration_id: integration.id,
            }
            .dispatch()
            .await?;
            return Ok(Processing::MediaServer);
        }
    }

    start_processing(playlist, &["progress", "vod_progress"], Some(resync_attempt), now).await?;
    // `$playlist->updated_at` after the update above
    let updated_at = Playlist::query()
        .filter(Playlist::id.eq(playlist.id))
        .value(Playlist::updated_at)
        .await?
        .flatten();
    let started = Started {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        updated_at,
        trigger: "filament_refresh",
    };
    let sync_run_id = sync_pipeline::start_import(&started, now).await?;
    crate::jobs::ProcessPlaylistImport {
        playlist_id: playlist.id,
        force: true,
        is_new: false,
        sync_run_id: Some(sync_run_id),
        queued_at: crate::support::app_time::instant().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    Ok(Processing::Import)
}

/// "Fetch Provider Series Metadata" (`ProcessPlaylistSeries`), or with `series` off, "Fetch
/// Provider VOD Metadata" (`ProcessPlaylistVod`): the playlist set processing, then the run.
pub async fn fetch_metadata(playlist: &Playlist, series: bool, overwrite: bool, now: Timestamp) -> laravel::Result<()> {
    let progress_column = if series { "series_progress" } else { "progress" };
    start_processing(playlist, &[progress_column], None, now).await?;
    if series {
        // `ProcessM3uImportSeries($playlist, force: true, overwriteExisting: ...)`
        ProcessSeriesMetadata {
            series_ids: None,
            playlist_id: Some(playlist.id),
            all_playlists: false,
            user_id: playlist.user_id,
            notify: true,
            overwrite_existing: overwrite,
            sync_stream_files: None,
            import: true,
        }
        .dispatch()
        .await?;
    } else {
        ProcessVodMetadata {
            channel_ids: None,
            playlist_id: Some(playlist.id),
            force: overwrite,
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// "Duplicate" (`DuplicatePlaylists`): the copy queued, as the editor's `DuplicatePlaylist`
/// job would queue it.
pub async fn duplicate(playlist: &Playlist, name: String) -> laravel::Result<()> {
    DuplicatePlaylist {
        options: DuplicateOptions {
            playlist_id: playlist.id,
            name,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "playlist_id": playlist.id }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Purge Series" (`PurgePlaylistSeries`): the playlist's `series()->delete()`, counted.
pub async fn purge_series(playlist: &Playlist) -> laravel::Result<u64> {
    Series::query()
        .filter(Series::playlist_id.eq(playlist.id))
        .delete()
        .await
}
