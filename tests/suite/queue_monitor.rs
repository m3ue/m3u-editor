//! Job Monitor: job attempts recorded by `listeners::queue_monitor`, listed by tab (admins
//! only), with Retry, the deletes and Clear History.

use std::time::Duration;

use app::listeners::queue_monitor::{Attempt, record};
use app::models::{QueueMonitor, User};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn attempt(job_id: &str, name: &str, queue: &str, attempt: i16) -> Attempt {
    Attempt {
        job_id: job_id.to_owned(),
        name: name.to_owned(),
        queue: queue.to_owned(),
        attempt,
    }
}

/// A job's first attempt failing for good, as the worker announces it: `JobFailed` with the
/// error, then `JobProcessed` with how long it ran.
async fn fail(job_id: &str, ran_for: Duration, message: &str) -> laravel::Result<()> {
    let job = attempt(job_id, "epg.process-import", "rust", 1);
    record(&job, Duration::ZERO, true, Some(message.to_owned())).await?;
    record(&job, ran_for, true, None).await
}

#[laravel::test]
async fn a_manual_retry_is_recorded_beside_the_failure(_app: Application) -> laravel::Result<()> {
    let rows = async || -> laravel::Result<Vec<(bool, Option<String>)>> {
        db::table("queue_monitor")
            .select(["failed", "exception_message"])
            .filter(col("job_id").eq("job-1"))
            .order_by("id")
            .get()
            .await
    };
    let failed = |message: &str| (true, Some(message.to_owned()));

    fail("job-1", Duration::from_secs(30), "Boom").await?;
    assert_eq!(rows().await?, [failed("Boom")]);
    let row = QueueMonitor::query().first().await?.or_abort(404)?;
    let ran_for = row.finished_at.or_abort(404)?.as_second() - row.started_at.or_abort(404)?.as_second();
    assert_eq!(ran_for, 30);

    // A retry runs the same job from attempt 1 again
    fail("job-1", Duration::from_secs(1), "Boom again").await?;
    assert_eq!(rows().await?, [failed("Boom"), failed("Boom again")]);
    record(
        &attempt("job-1", "epg.process-import", "rust", 1),
        Duration::from_secs(1),
        false,
        None,
    )
    .await?;
    assert_eq!(rows().await?, [failed("Boom"), failed("Boom again"), (false, None)]);
    Ok(())
}

#[laravel::test]
async fn job_monitor_lists_retries_and_clears_job_attempts(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    record(
        &attempt("job-1", "playlist.process-import", "rust", 1),
        Duration::from_secs(125),
        false,
        None,
    )
    .await?;
    // The failure's own event comes first, then the attempt's, which finishes the same row
    fail("job-2", Duration::from_millis(450), "Boom").await?;
    record(
        &attempt("job-3", "dvr.record", "dvr", 2),
        Duration::from_secs(5),
        false,
        None,
    )
    .await?;
    assert_eq!(QueueMonitor::query().count().await?, 3);
    let failed = QueueMonitor::query()
        .filter(QueueMonitor::job_id.eq("job-2"))
        .first()
        .await?
        .or_abort(404)?;
    assert!(failed.failed);
    assert_eq!(failed.exception_message.as_deref(), Some("Boom"));

    app.get("/queue-monitor/queue-monitors")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    app.get("/queue-monitor/queue-monitors")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("queue-monitor/Index")
        .has_count("stats", 4)
        .equals("stats.1.value", "2")
        .equals("stats.2.value", "1")
        .has_count("table.rows", 3)
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.2.badge", 2)
        .equals("table.tabs.3.badge", 1);
    app.get("/queue-monitor/queue-monitors?activeTab=failed")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.name", "Epg Process Import")
        .equals("table.rows.0.cells.duration_ms", "1s")
        .equals("table.rows.0.cells.exception_message", "Boom");
    app.get("/queue-monitor/queue-monitors?queue=dvr")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.duration_ms", "5s");

    // Not in the failed jobs table any more, so there's nothing to retry
    app.post(format!("/queue-monitor/queue-monitors/{}/retry", failed.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    app.post("/queue-monitor/queue-monitors/retry")
        .acting_as(&admin)
        .json(serde_json::json!({"keys": [failed.id.to_string()]}))
        .await
        .assert_redirect();

    app.delete(format!("/queue-monitor/queue-monitors/{}", failed.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(QueueMonitor::query().count().await?, 2);

    db::table("queue_monitor")
        .insert(
            Values::new()
                .set("job_id", "job-4")
                .set("name", "App\\Jobs\\StillRunning")
                .set("started_at", laravel::now())
                .set("attempt", 1),
        )
        .await?;
    app.delete("/queue-monitor/queue-monitors/history")
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(QueueMonitor::query().count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn reset_queue_restarts_the_workers_and_fails_whats_processing(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;
    let processes = laravel::process::fake();
    let playlist = |name: &str, status: &str| {
        Values::new()
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", admin.id)
            .set("status", status)
            .set("progress", 40)
            .set("channels", 12)
            .set(
                "processing",
                serde_json::json!({"live_processing": true, "vod_processing": false, "series_processing": false}),
            )
    };
    let syncing: i64 = db::table("playlists")
        .insert_get_id(playlist("Syncing", "processing"), "id")
        .await?;
    let done: i64 = db::table("playlists")
        .insert_get_id(playlist("Done", "completed"), "id")
        .await?;
    for playlist in [syncing, done] {
        db::table("sync_runs")
            .insert(
                Values::new()
                    .set("playlist_id", playlist)
                    .set("user_id", admin.id)
                    .set("trigger", "test")
                    .set("phases", serde_json::json!(["import"]))
                    .set("phase_statuses", serde_json::json!({"import": "running"}))
                    .set("context", serde_json::json!({}))
                    .set("status", "running"),
            )
            .await?;
    }
    let epg: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("user_id", admin.id)
                .set("status", "completed")
                .set("processing", true)
                .set("progress", 30)
                .set("errors", "Old"),
            "id",
        )
        .await?;
    let map: i64 = db::table("epg_maps")
        .insert_get_id(
            Values::new()
                .set("name", "Map")
                .set("uuid", laravel::str::uuid())
                .set("user_id", admin.id)
                .set("epg_id", epg)
                .set("status", "processing")
                .set("processing", true)
                .set("progress", 60),
            "id",
        )
        .await?;

    app.post("/queue-monitor/queue-monitors/reset-queue")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    processes.assert_nothing_ran();

    app.post("/queue-monitor/queue-monitors/reset-queue")
        .acting_as(&admin)
        .await
        .assert_redirect_to("/");
    let commands: Vec<Vec<String>> = processes
        .ran()
        .iter()
        .map(|process| {
            process
                .arguments()
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        })
        .collect();
    // An interrupted sync's run ends too, so the next sync isn't held up by it
    let runs: Vec<(i64, String)> = db::table("sync_runs")
        .select(["playlist_id", "status"])
        .order_by(col("playlist_id").asc())
        .get()
        .await?;
    assert_eq!(runs, [(syncing, "failed".into()), (done, "running".into())]);
    assert_eq!(
        commands,
        [
            vec!["horizon:terminate".to_owned()],
            vec![
                "horizon:clear".to_owned(),
                "--queue=rust".to_owned(),
                "--force".to_owned()
            ],
            vec![
                "horizon:clear".to_owned(),
                "--queue=rust-dvr".to_owned(),
                "--force".to_owned()
            ],
            vec![
                "horizon:clear".to_owned(),
                "--queue=rust-cache".to_owned(),
                "--force".to_owned()
            ],
            vec![
                "horizon:clear".to_owned(),
                "--queue=rust-aiostreams".to_owned(),
                "--force".to_owned()
            ],
            vec![
                "horizon:clear".to_owned(),
                "--queue=rust-sd".to_owned(),
                "--force".to_owned()
            ],
        ]
    );

    let (status, progress, channels, processing): (String, f64, i32, serde_json::Value) = db::table("playlists")
        .filter(col("id").eq(syncing))
        .select(["status", "progress", "channels", "processing"])
        .first()
        .await?
        .expect("the playlist");
    assert_eq!((status.as_str(), progress, channels), ("failed", 0.0, 0));
    assert_eq!(processing["live_processing"], serde_json::json!(false));
    let untouched: String = db::table("playlists")
        .filter(col("id").eq(done))
        .value("status")
        .await?
        .expect("status");
    assert_eq!(untouched, "completed");
    let (status, processing, errors): (String, bool, Option<String>) = db::table("epgs")
        .filter(col("id").eq(epg))
        .select(["status", "processing", "errors"])
        .first()
        .await?
        .expect("the EPG");
    assert_eq!((status.as_str(), processing, errors), ("failed", false, None));
    let (status, progress, errors): (String, f64, Option<String>) = db::table("epg_maps")
        .filter(col("id").eq(map))
        .select(["status", "progress", "errors"])
        .first()
        .await?
        .expect("the map");
    assert_eq!(
        (status.as_str(), progress, errors.as_deref()),
        (
            "failed",
            0.0,
            Some("The EPG mapping process was interrupted and has been marked as failed.")
        )
    );
    Ok(())
}

#[laravel::test]
async fn the_queue_indicator_is_for_admins(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    // It comes with the app shell's live status, which everyone polls
    app.get("/live-status")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_json_path("queue", serde_json::Value::Null);
    app.get("/live-status")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_json_path("queue.running", 0)
        .assert_json_count_at("queue.running_jobs", 0);
    // Not `upcoming`: it lists Horizon's pending jobs in Redis, which the test files before this
    // one share, so what it holds depends on them
    Ok(())
}
