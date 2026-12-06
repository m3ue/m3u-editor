//! The editor's `SyncPipelineService`, as far as the panel starts it: a playlist import's
//! sync run (`startImport()`). The rest of the pipeline is still the editor's jobs.

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use crate::support::php_cache::CacheLock;

/// A playlist as `startImport()` reads it.
pub struct Started<'a> {
    pub playlist_id: i64,
    pub user_id: Option<i64>,
    /// `$playlist->updated_at`, as the editor stored it (its wall clock).
    pub updated_at: Option<Timestamp>,
    pub trigger: &'a str,
}

/// `SyncPipelineService::startImport()`: the playlist's running sync run, unless it went
/// quiet after its import (then it's failed and replaced), else a new one at the Import
/// phase. Under the editor's `sync_pipeline_start:{id}` cache lock; `now` is the app
/// timezone's wall clock, to the second.
pub async fn start_import(playlist: &Started<'_>, now: Timestamp) -> laravel::Result<i64> {
    let name = format!("sync_pipeline_start:{}", playlist.playlist_id);
    // `Cache::lock($key, 10)->block(5, ...)`: a lock still held after 5 seconds throws
    let Some(lock) = CacheLock::block(&name, 10, 5).await else {
        return Err(laravel::Error::msg(format!(
            "Unable to acquire lock [{name}] within 5 seconds"
        )));
    };
    let started = start_locked(playlist, now).await;
    lock.release().await;
    started
}

async fn start_locked(playlist: &Started<'_>, now: Timestamp) -> laravel::Result<i64> {
    let existing = db::table("sync_runs")
        .select(["id", "updated_at", "phase_statuses"])
        .filter(col("playlist_id").eq(playlist.playlist_id))
        .filter(col("status").eq("running"))
        .order_by(col("started_at").desc())
        .first::<(i64, Option<Timestamp>, Value)>()
        .await?;

    if let Some((id, updated_at, phase_statuses)) = existing {
        let stale_minutes = crate::config::editor().sync_run_stale_minutes();
        // `$existing->updated_at?->max($playlist->updated_at) ?? $playlist->updated_at`
        // (Carbon's `max(null)` compares with now)
        let heartbeat = match updated_at {
            Some(run) => Some(run.max(playlist.updated_at.unwrap_or(now))),
            None => playlist.updated_at,
        };
        let cutoff = now - stale_minutes.minutes();
        let stale = import_complete(&phase_statuses) && heartbeat.is_none_or(|heartbeat| heartbeat < cutoff);
        if !stale {
            tracing::info!(
                run = id,
                playlist = playlist.playlist_id,
                trigger = playlist.trigger,
                "SyncPipeline: startImport skipped, a run is already active"
            );
            return Ok(id);
        }
        db::table("sync_runs")
            .filter(col("id").eq(id))
            .update(
                Values::new()
                    .set("status", "failed")
                    .set("finished_at", now)
                    .set("updated_at", now),
            )
            .await?;
        tracing::info!(
            stale_run = id,
            playlist = playlist.playlist_id,
            trigger = playlist.trigger,
            "SyncPipeline: startImport failed a stale run (import complete, no heartbeat for {stale_minutes}+ minutes)"
        );
    }

    db::table("sync_runs")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist.playlist_id)
                .set("user_id", playlist.user_id)
                .set("trigger", playlist.trigger)
                .set("status", "running")
                .set("current_phase", "import")
                .set("phases", json!(["import"]))
                .set("phase_statuses", json!({}))
                .set(
                    "context",
                    json!({ "playlist_id": playlist.playlist_id, "user_id": playlist.user_id }),
                )
                .set("started_at", now)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await
}

/// `isPhaseComplete(SyncRunPhase::Import)`: its status (a legacy string, or the enriched
/// `{status, at}` object) is completed or skipped.
fn import_complete(phase_statuses: &Value) -> bool {
    let status = match phase_statuses.get("import") {
        Some(Value::String(status)) => Some(status.as_str()),
        Some(Value::Object(entry)) => entry.get("status").and_then(Value::as_str),
        _ => None,
    };
    matches!(status, Some("completed" | "skipped"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::import_complete;

    #[test]
    fn reads_both_phase_status_shapes() {
        assert!(import_complete(&json!({"import": "completed"})));
        assert!(import_complete(
            &json!({"import": {"status": "skipped", "at": "2026-12-01T00:00:00Z"}})
        ));
        assert!(!import_complete(&json!({"import": "running"})));
        assert!(!import_complete(&json!({})));
        assert!(!import_complete(&json!([])));
    }
}
