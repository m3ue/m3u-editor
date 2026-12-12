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
    record(
        &attempt("job-2", "epg.process-import", "rust", 1),
        Duration::from_millis(450),
        true,
        None,
    )
    .await?;
    // The failure's own event finishes the attempt's row with its error
    record(
        &attempt("job-2", "epg.process-import", "rust", 1),
        Duration::ZERO,
        true,
        Some("Boom".to_owned()),
    )
    .await?;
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
