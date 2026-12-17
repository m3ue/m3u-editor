//! The commands the container runs once at boot (`docker/db-init.sh`), before the queue
//! picks up work: the syncs a restart left stuck, and the files of deleted playlists and EPGs.

use std::collections::HashSet;
use std::path::Path;

use laravel::console::{Console, command};
use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::jobs::{ProcessEpgImport, StartEpgCache};
use crate::models::{Epg, Playlist};
use crate::notifications::Notification;
use crate::playlist::actions;

/// `app:reset-sync-process`: the playlists and EPGs a restart left mid-sync, restarted when
/// they sync automatically, else put back to pending (a playlist) or failed (an EPG), each
/// owner told. The worker's main queue is cleared first, so a stale import doesn't run too.
#[command("app:reset-sync-process")]
pub async fn reset_sync_process(console: &mut Console) -> laravel::Result<()> {
    clear_main_queue().await;

    let running_runs: Vec<i64> = db::table("sync_runs")
        .select(["playlist_id"])
        .filter(col("status").eq("running"))
        .get::<(Option<i64>,)>()
        .await?
        .into_iter()
        .filter_map(|(id,)| id)
        .collect();
    let playlists = Playlist::query()
        .filter(Playlist::status.ne("completed") | Playlist::id.is_in(running_runs))
        .get()
        .await?;
    let epgs = Epg::query().filter(Epg::status.ne("completed")).get().await?;

    if playlists.is_empty() && epgs.is_empty() {
        console.info("No stuck Playlists or EPGs found.");
        return Ok(());
    }

    let now = fresh_timestamp().await?;
    for playlist in &playlists {
        console.info(format!("Resetting stuck Playlist: {}", playlist.name));
        reset_playlist(playlist, now).await?;
        if let Some(user_id) = playlist.user_id {
            let body = if playlist.auto_sync {
                "The Playlist sync appeared to be stuck and has been reset. A new sync has been started automatically."
            } else {
                "The Playlist sync appeared to be stuck and has been reset. Please manually restart the sync if needed."
            };
            Notification::warning()
                .title(format!("Playlist Sync Reset: \"{}\"", playlist.name))
                .body(body)
                .send_to(user_id)
                .await?;
        }
    }

    for epg in &epgs {
        console.info(format!("Resetting stuck EPG: {}", epg.name));
        let phase = reset_epg(epg, now).await?;
        let restarted = if epg.auto_sync {
            "A new sync has been started automatically."
        } else {
            "Please manually restart the sync if needed."
        };
        Notification::warning()
            .title(format!("EPG Processing Reset: \"{}\"", epg.name))
            .body(format!(
                "The EPG appeared to be stuck in {phase} phase and has been reset. {restarted}"
            ))
            .send_to(epg.user_id)
            .await?;
    }
    Ok(())
}

/// `horizon:clear` on the worker's main queue, where the imports run. A failure is logged:
/// the reset itself still goes on.
async fn clear_main_queue() {
    let Ok(binary) = std::env::current_exe() else {
        return;
    };
    let command = vec![
        binary.to_string_lossy().into_owned(),
        "horizon:clear".to_owned(),
        format!("--queue={}", crate::config::queue_name()),
        "--force".to_owned(),
    ];
    let failure = match laravel::process::run(command).await {
        Ok(output) => output.ensure_successful().err().map(|error| error.to_string()),
        Err(error) => Some(error.to_string()),
    };
    if let Some(error) = failure {
        tracing::error!("Failed to clear the queue at boot: {error}");
    }
}

/// A stuck playlist: its running sync runs failed, so the restart starts a fresh one, then
/// synced again, or left pending for the user to sync.
async fn reset_playlist(playlist: &Playlist, now: Timestamp) -> laravel::Result<()> {
    db::table("sync_runs")
        .filter(col("playlist_id").eq(playlist.id))
        .filter(col("status").eq("running"))
        .update(
            Values::new()
                .set("status", "failed")
                .set("finished_at", now)
                .set("updated_at", now),
        )
        .await?;

    if playlist.auto_sync {
        actions::process_as(playlist, true, "reset_sync_process", now).await?;
        return Ok(());
    }

    let mut processing = match &playlist.processing {
        Some(Value::Object(flags)) => flags.clone(),
        _ => Default::default(),
    };
    for flag in ["live_processing", "vod_processing", "series_processing"] {
        processing.insert(flag.to_owned(), json!(false));
    }
    Playlist::query()
        .filter(Playlist::id.eq(playlist.id))
        .update_values(
            Values::new()
                .set("processing", Value::Object(processing))
                .set("status", "pending")
                .set("errors", None::<String>)
                .set("progress", 0)
                .set("series_progress", 0)
                .set("vod_progress", 0)
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}

/// A stuck EPG, by the phase it stopped in (its import, or the cache after it): synced again,
/// or failed for the user to sync. Returns the phase, for the owner's notification.
async fn reset_epg(epg: &Epg, now: Timestamp) -> laravel::Result<String> {
    let stored_phase = db::table("epgs")
        .filter(col("id").eq(epg.id))
        .value::<Option<String>>("processing_phase")
        .await?
        .flatten();
    let phase = stored_phase.unwrap_or_else(|| if epg.synced.is_some() { "cache" } else { "import" }.to_owned());

    if epg.auto_sync {
        if phase == "cache" {
            StartEpgCache {
                uuid: epg.uuid.to_string(),
                notify: true,
            }
            .dispatch()
            .await?;
        } else {
            ProcessEpgImport::new(epg.id, true).dispatch().await?;
        }
        return Ok(phase);
    }

    let mut values = Values::new()
        .set("status", "failed")
        .set("processing", false)
        .set("processing_started_at", None::<Timestamp>)
        .set("processing_phase", None::<String>)
        .set("updated_at", now);
    values = if phase == "cache" {
        values
            .set("is_cached", false)
            .set("errors", "Cache generation appeared to hang and was reset.")
    } else {
        values
            .set(
                "errors",
                "Import appeared to hang and was reset. Please try syncing again.",
            )
            .set("progress", 100)
    };
    db::table("epgs").filter(col("id").eq(epg.id)).update(values).await?;
    Ok(phase)
}

/// `app:cleanup-stale-files`: the playlist and EPG folders and files on the local disk whose
/// playlist or EPG is gone (named by its UUID), keeping each one's uploaded file, and the
/// playlist guides another version cached.
#[command("app:cleanup-stale-files")]
pub async fn cleanup_stale_files(
    /// Delete without asking.
    #[arg(long)]
    force: bool,
    /// List what would be deleted, deleting nothing.
    #[arg(long)]
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    if dry_run {
        console.info("[DRY RUN] No files will be deleted.");
    } else if !force
        && !console
            .confirm("This will delete stale playlist and EPG files. Continue?")
            .await?
    {
        console.info("Cancelled.");
        return Ok(());
    }

    let disk = crate::support::storage::local_disk();
    let mut counts = Counts::default();

    let playlists = known(
        Playlist::query()
            .get()
            .await?
            .into_iter()
            .map(|playlist| (playlist.uuid, playlist.uploads)),
    );
    for base in ["playlist", "playlist-epg-files"] {
        cleanup_directories(&disk.join(base), &playlists.uuids, dry_run, &mut counts, console);
    }
    cleanup_loose_files(&disk.join("playlist"), &playlists, dry_run, &mut counts, console);
    cleanup_old_guides(&disk.join("playlist-epg-files"), dry_run, &mut counts, console);

    let epgs = known(
        Epg::query()
            .get()
            .await?
            .into_iter()
            .map(|epg| (epg.uuid.to_string(), epg.uploads)),
    );
    for base in ["epg", "epg-cache"] {
        cleanup_directories(&disk.join(base), &epgs.uuids, dry_run, &mut counts, console);
    }
    cleanup_loose_files(&disk.join("epg"), &epgs, dry_run, &mut counts, console);

    let label = if dry_run { "Would remove" } else { "Removed" };
    console.info(format!(
        "{label} {} director{} and {} file{}.",
        counts.dirs,
        if counts.dirs == 1 { "y" } else { "ies" },
        counts.files,
        if counts.files == 1 { "" } else { "s" },
    ));
    Ok(())
}

#[derive(Default)]
struct Counts {
    dirs: usize,
    files: usize,
}

/// A table's UUIDs, and the file names of its uploads.
struct Known {
    uuids: HashSet<String>,
    uploads: HashSet<String>,
}

fn known(rows: impl Iterator<Item = (String, Option<String>)>) -> Known {
    let mut known = Known {
        uuids: HashSet::new(),
        uploads: HashSet::new(),
    };
    for (uuid, uploads) in rows {
        if !uuid.is_empty() {
            known.uuids.insert(uuid);
        }
        for path in upload_paths(uploads.as_deref()) {
            if let Some(name) = Path::new(&path).file_name() {
                known.uploads.insert(name.to_string_lossy().into_owned());
            }
        }
    }
    known
}

/// Every path in an `uploads` column (an array cast: a JSON list, a JSON string, or a path
/// written as is).
fn upload_paths(uploads: Option<&str>) -> Vec<String> {
    let Some(uploads) = uploads.filter(|uploads| !uploads.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Value>(uploads) {
        Ok(Value::Array(paths)) => paths.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Ok(Value::String(path)) => vec![path],
        Ok(_) => Vec::new(),
        Err(_) => vec![uploads.to_owned()],
    }
}

/// The subfolders of `base` not named after a known UUID.
fn cleanup_directories(
    base: &Path,
    uuids: &HashSet<String>,
    dry_run: bool,
    counts: &mut Counts,
    console: &mut Console,
) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if uuids.contains(&name) {
            continue;
        }
        console.line(format!("  Removing directory: {}", path.display()));
        if !dry_run && let Err(error) = std::fs::remove_dir_all(&path) {
            tracing::warn!("Could not remove {}: {error}", path.display());
        }
        counts.dirs += 1;
    }
}

/// The files directly in `base` whose stem isn't a known UUID and whose name isn't a known
/// upload.
fn cleanup_loose_files(base: &Path, known: &Known, dry_run: bool, counts: &mut Counts, console: &mut Console) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if known.uuids.contains(&stem) || known.uploads.contains(&name) {
            continue;
        }
        console.line(format!("  Removing file: {}", path.display()));
        if !dry_run && let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!("Could not remove {}: {error}", path.display());
        }
        counts.files += 1;
    }
}

/// The cached playlist guides another version wrote (without `epg::CACHE_VERSION` in their
/// names), which this one never serves.
fn cleanup_old_guides(base: &Path, dry_run: bool, counts: &mut Counts, console: &mut Console) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_file() || crate::playlist::output::epg::is_current_cache_file(&name) {
            continue;
        }
        console.line(format!("  Removing file: {}", path.display()));
        if !dry_run && let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!("Could not remove {}: {error}", path.display());
        }
        counts.files += 1;
    }
}

/// `app:update-check`: the latest version published for the build's branch, and the recent
/// releases saved for Release Logs, as the hourly schedule checks them. The container runs it
/// at boot so a fresh install shows its update status at once.
#[command("app:update-check")]
pub async fn update_check(console: &mut Console) -> laravel::Result<()> {
    let check = crate::support::update_check::run().await;
    if check.update_available() {
        console.info(format!(
            "Update available! Latest version: {}, installed version: {}",
            check.remote, check.installed
        ));
    } else {
        console.info(format!("Up to date (installed version: {}).", check.installed));
    }
    Ok(())
}
