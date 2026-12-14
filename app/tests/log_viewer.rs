//! Debug Logs: the log files under `LOG_DIR` (admins only), parsed, filtered and paged, with
//! Download and Clear log.

use app::models::User;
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

/// The test's log directory.
fn log_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("m3ue-log-viewer-test")
}

fn app_with_logs() -> Application {
    app::testing::configure()
        .with_env("LOG_DIR", log_dir().to_string_lossy().as_ref())
        .create()
}

#[laravel::test(app = app_with_logs)]
async fn debug_logs_lists_filters_and_clears_entries(app: Application) -> laravel::Result<()> {
    let dir = log_dir();
    std::fs::create_dir_all(&dir)?;
    let log = dir.join("laravel-2026-12-12.log");
    std::fs::write(
        &log,
        "[2026-12-12 10:00:00] local.INFO: Sync started {\"playlist\":1}\n\
         [2026-12-12 10:00:05] local.ERROR: Sync failed\n#0 /app/Job.php(10)\n\
         [2026-12-12 10:00:09] local.DEBUG: Done\n",
    )?;
    std::fs::write(dir.join("laravel.log"), "ignored")?;
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    app.get("/log-viewer").acting_as(&bob).await.assert_forbidden();
    app.get("/log-viewer")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("log-viewer/Index")
        .has_count("files", 1)
        .equals("file", "laravel-2026-12-12.log")
        .equals("total", 3)
        .equals("entries.0.message", "Done")
        .equals("entries.2.context", "{\"playlist\":1}")
        .has_count("actions", 2);
    app.get("/log-viewer?level=error&search=job.php")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("total", 1)
        .equals("entries.0.stack", "#0 /app/Job.php(10)");
    app.get("/log-viewer?per_page=25&page=2")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("entries", 0)
        .equals("pages", 1);

    app.get("/log-viewer/download?file=laravel-2026-12-12.log")
        .acting_as(&admin)
        .await
        .assert_ok();
    app.get("/log-viewer/download?file=../../.env")
        .acting_as(&admin)
        .await
        .assert_not_found();

    app.delete("/log-viewer?file=laravel-2026-12-12.log")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    app.delete("/log-viewer?file=laravel-2026-12-12.log")
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(std::fs::read_to_string(&log)?, "");

    std::fs::remove_file(&log)?;
    std::fs::remove_file(dir.join("laravel.log"))?;
    std::fs::remove_dir(&dir)?;
    Ok(())
}
