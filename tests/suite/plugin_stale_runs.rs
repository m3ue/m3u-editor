//! #1926: a plugin run whose worker stopped (a container restart mid-run) is marked stale
//! instead of staying running forever, even once a cancel was asked for.

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;

use app::models::ExtensionPluginRun;
use app::plugins::manager;

async fn run(
    plugin: i64,
    status: &str,
    started_minutes_ago: Option<i64>,
    heartbeat_minutes_ago: Option<i64>,
) -> laravel::Result<i64> {
    let now = laravel::now();
    let ago = |minutes: i64| now.checked_sub(minutes.minutes()).unwrap();
    let mut values = Values::new()
        .set("extension_plugin_id", plugin)
        .set("trigger", "manual")
        .set("invocation_type", "action")
        .set("action", "waiting")
        .set("status", status)
        .set("progress_message", "Waiting for cancel")
        .set("created_at", ago(400))
        .set("updated_at", ago(started_minutes_ago.unwrap_or(0)));
    if let Some(minutes) = started_minutes_ago {
        values = values.set("started_at", ago(minutes));
    }
    if let Some(minutes) = heartbeat_minutes_ago {
        values = values.set("last_heartbeat_at", ago(minutes));
    }
    db::table("extension_plugin_runs").insert_get_id(values, "id").await
}

async fn state(id: i64) -> laravel::Result<(String, bool, bool, Option<String>)> {
    let run = ExtensionPluginRun::query()
        .filter(ExtensionPluginRun::id.eq(id))
        .first()
        .await?
        .or_abort(404)?;
    Ok((
        run.status,
        run.finished_at.is_some(),
        run.stale_at.is_some(),
        run.summary,
    ))
}

#[laravel::test]
async fn a_run_whose_worker_stopped_is_marked_stale(_app: Application) -> laravel::Result<()> {
    let plugin = db::table("extension_plugins")
        .insert_get_id(
            Values::new()
                .set("plugin_id", "fixture")
                .set("name", "Fixture")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;

    // The issue's run: the worker restarted 36 minutes ago, and a cancel was asked for since
    let interrupted = run(plugin, "running", Some(37), Some(36)).await?;
    db::table("extension_plugin_runs")
        .filter(col("id").eq(interrupted))
        .update(Values::new().set("cancel_requested", true))
        .await?;
    let healthy = run(plugin, "running", Some(40), Some(1)).await?;
    let silent_but_young = run(plugin, "running", Some(60), None).await?;
    let silent_and_old = run(plugin, "running", Some(400), None).await?;
    let queued_recently = run(plugin, "pending", None, None).await?;
    let queued_long_ago = run(plugin, "pending", Some(400), None).await?;
    let completed = run(plugin, "completed", Some(400), Some(399)).await?;

    assert_eq!(manager::recover_stale_runs(15, 365).await?, 3);

    let (status, finished, stale, summary) = state(interrupted).await?;
    assert_eq!((status.as_str(), finished, stale), ("stale", true, true));
    assert_eq!(summary.as_deref(), Some("Waiting for cancel"));
    assert_eq!(state(silent_and_old).await?.0, "stale");
    assert_eq!(state(queued_long_ago).await?.0, "stale");
    for id in [healthy, silent_but_young] {
        assert_eq!(state(id).await?.0, "running");
    }
    assert_eq!(state(queued_recently).await?.0, "pending");
    assert_eq!(state(completed).await?.0, "completed");

    let warnings = db::table("extension_plugin_run_logs")
        .filter(col("extension_plugin_run_id").eq(interrupted) & col("level").eq("warning"))
        .count()
        .await?;
    assert_eq!(warnings, 1);

    // A second sweep finds nothing left
    assert_eq!(manager::recover_stale_runs(15, 365).await?, 0);
    Ok(())
}
