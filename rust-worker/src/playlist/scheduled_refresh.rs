//! `app:refresh-playlist` without a playlist, every minute from the scheduler: reset the
//! playlists whose sync went quiet, then queue the import of each auto-synced playlist that's
//! due (its sync interval passed since it last synced) or failed with retries left.

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use super::profiles;
use super::sync_pipeline::{self, Started};
use crate::jobs::ProcessPlaylistImport;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// A playlist as the refresh reads it.
#[derive(Debug, db::FromRow)]
struct Candidate {
    id: i64,
    user_id: Option<i64>,
    status: String,
    synced: Option<Timestamp>,
    sync_interval: Option<String>,
    resync_attempt: i16,
    auto_resync_on_failure: bool,
    auto_resync_retries: i16,
    updated_at: Option<Timestamp>,
}

/// Returns how many playlists it queued.
pub async fn refresh_due_playlists() -> laravel::Result<usize> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    // The editor's columns hold its wall clock
    let now = app_time::to_second(app_time::now(&timezone));

    reset_stuck(now).await?;

    let playlists: Vec<Candidate> = db::table("playlists")
        .select([
            "id",
            "user_id",
            "status",
            "synced",
            "sync_interval",
            "resync_attempt",
            "auto_resync_on_failure",
            "auto_resync_retries",
            "updated_at",
        ])
        .filter(col("status").ne("processing") & col("auto_sync").eq(true) & col("is_network_playlist").eq(false))
        .order_by(col("id").asc())
        .get()
        .await?;
    let cooldown = settings.failed_retry_cooldown_minutes();
    let mut count = 0;
    for playlist in playlists {
        let failed = playlist.status == "failed";
        // Failed retries wait out a cooldown, so a broken source can't run away with the CPU
        let since_update = playlist
            .updated_at
            .map_or(i64::MAX, |updated| (now.as_second() - updated.as_second()) / 60);
        if failed && since_update < cooldown {
            continue;
        }
        // A failed sync retries right away while it has automatic resync attempts left
        if failed && playlist.auto_resync_on_failure && playlist.resync_attempt < playlist.auto_resync_retries {
            update(
                playlist.id,
                Values::new().set("resync_attempt", playlist.resync_attempt + 1),
                now,
            )
            .await?;
            queue_import(&playlist, true, now).await?;
            count += 1;
            continue;
        }
        // Otherwise the next scheduled sync (a failed playlist's counted from its last attempt)
        let interval = playlist.sync_interval.as_deref().unwrap_or_default();
        let last_run = playlist.synced.unwrap_or_else(|| now - (365 * 24).hours());
        let last_run = app_time::from_wall_clock(last_run, &timezone);
        let Some(next_due) = crate::support::cron::next_sync_after(interval, &timezone, last_run) else {
            // `new CronExpression()` throws for an invalid interval, ending PHP's whole run;
            // only this playlist is skipped here
            tracing::warn!(
                playlist = playlist.id,
                interval,
                "skipping a playlist whose sync interval isn't valid"
            );
            continue;
        };
        if app_time::instant() >= next_due.timestamp() {
            // Each scheduled sync gets a fresh set of retry attempts
            if playlist.resync_attempt > 0 {
                update(playlist.id, Values::new().set("resync_attempt", 0), now).await?;
            }
            queue_import(&playlist, failed, now).await?;
            count += 1;
        }
    }
    Ok(count)
}

/// Playlists processing with no update for `STUCK_PROCESSING_MINUTES` are reset to pending,
/// their running sync runs failed so the next import starts a fresh one.
async fn reset_stuck(now: Timestamp) -> laravel::Result<()> {
    let minutes = crate::config::editor().stuck_processing_minutes();
    let stuck: Vec<(i64, Option<Value>)> = db::table("playlists")
        .select(["id", "processing"])
        .filter(col("status").eq("processing") & col("updated_at").lt(now - minutes.minutes()))
        .order_by(col("id").asc())
        .get()
        .await?;
    for (id, processing) in stuck {
        db::table("sync_runs")
            .filter(col("playlist_id").eq(id) & col("status").eq("running"))
            .update(
                Values::new()
                    .set("status", "failed")
                    .set("finished_at", now)
                    .set("updated_at", now),
            )
            .await?;
        let mut processing = match processing {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        for flag in ["live_processing", "vod_processing", "series_processing"] {
            processing.insert(flag.to_owned(), json!(false));
        }
        update(
            id,
            Values::new()
                .set("status", "pending")
                .set("synced", None::<Timestamp>)
                .set("processing", Value::Object(processing)),
            now,
        )
        .await?;
    }
    Ok(())
}

/// `$playlist->update(...)`, with its `updated` hooks (`PlaylistListener::handlePlaylistUpdated()`).
async fn update(id: i64, values: Values, now: Timestamp) -> laravel::Result<()> {
    db::table("playlists")
        .filter(col("id").eq(id))
        .update(values.set("updated_at", now))
        .await?;
    profiles::playlist_updated(id).await
}

/// `startImport()` with the "scheduled_refresh" trigger, then `RustWorker::importPlaylist()`.
async fn queue_import(playlist: &Candidate, force: bool, now: Timestamp) -> laravel::Result<()> {
    // `$playlist->updated_at` after any update above
    let updated_at = db::table("playlists")
        .filter(col("id").eq(playlist.id))
        .value::<Option<Timestamp>>("updated_at")
        .await?
        .flatten();
    let started = Started {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        updated_at,
        trigger: "scheduled_refresh",
    };
    let sync_run_id = sync_pipeline::start_import(&started, now).await?;
    ProcessPlaylistImport {
        playlist_id: playlist.id,
        force,
        is_new: false,
        sync_run_id: Some(sync_run_id),
        queued_at: app_time::instant().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch()
    .await?;
    Ok(())
}
