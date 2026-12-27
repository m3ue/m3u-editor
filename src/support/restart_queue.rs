//! Reset Queue (`RestartQueue` and `app:restart-queue`): Horizon told to restart, every queue
//! the worker works cleared, and the playlists, EPGs and EPG maps left processing marked failed.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use serde_json::json;

use crate::config;

/// What PHP gives an EPG map the reset stopped.
const MAP_INTERRUPTED: &str = "The EPG mapping process was interrupted and has been marked as failed.";

/// The queues the worker's supervisors work (`app::supervisors`).
fn queues() -> [String; 5] {
    [
        config::queue_name(),
        config::dvr_queue_name(),
        config::cache_queue_name(),
        config::aiostreams_queue_name(),
        config::schedules_direct_queue_name(),
    ]
}

/// `horizon:terminate` and `horizon:clear` for each queue, run as the worker's own commands. A
/// command that fails is logged and the rest still run, as PHP's `Artisan::call()` went on.
async fn restart_workers() -> laravel::Result<()> {
    let binary = std::env::current_exe()?.to_string_lossy().into_owned();
    let mut commands = vec![vec![binary.clone(), "horizon:terminate".to_owned()]];
    for queue in queues() {
        commands.push(vec![
            binary.clone(),
            "horizon:clear".to_owned(),
            format!("--queue={queue}"),
            "--force".to_owned(),
        ]);
    }
    for command in commands {
        let label = command[1..].join(" ");
        let failure = match laravel::process::run(command).await {
            Ok(output) => output.ensure_successful().err().map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(error) = failure {
            tracing::error!("Failed to restart queue ({label}): {error}");
        }
    }
    Ok(())
}

/// `RestartQueue::handle()`. PHP's `orWhere('processing', true)` compares the playlists' jsonb
/// flags with `'1'`, which no row equals, so only the status picks the playlists.
pub async fn reset(now: Timestamp) -> laravel::Result<()> {
    restart_workers().await?;
    // Their runs end too, or the next sync would wait on an import that's gone
    let processing = db::table("playlists")
        .filter(col("status").eq("processing"))
        .select(["id"]);
    db::table("sync_runs")
        .filter(col("status").eq("running") & col("playlist_id").is_in(processing))
        .update(
            Values::new()
                .set("status", "failed")
                .set("finished_at", now)
                .set("updated_at", now),
        )
        .await?;
    db::table("playlists")
        .filter(col("status").eq("processing"))
        .update(
            Values::new()
                .set("status", "failed")
                .set(
                    "processing",
                    json!({"live_processing": false, "vod_processing": false, "series_processing": false}),
                )
                .set("progress", 0)
                .set("series_progress", 0)
                .set("vod_progress", 0)
                .set("channels", 0)
                .set("synced", None::<Timestamp>)
                .set("errors", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    db::table("epgs")
        .filter(col("status").eq("processing") | col("processing").eq(true))
        .update(
            Values::new()
                .set("status", "failed")
                .set("processing", false)
                .set("progress", 0)
                .set("sd_progress", 0)
                .set("cache_progress", 0)
                .set("synced", None::<Timestamp>)
                .set("errors", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    db::table("epg_maps")
        .filter(col("status").eq("processing") | col("processing").eq(true))
        .update(
            Values::new()
                .set("status", "failed")
                .set("processing", false)
                .set("progress", 0)
                .set("errors", MAP_INTERRUPTED)
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}
