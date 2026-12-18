//! System Health: the report's sections (admins only), Refresh, and the PostgreSQL rollback
//! copy's delete, queued.

use app::jobs::DeletePostgresRollbackCopies;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::queue;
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

#[laravel::test]
async fn system_health_reports_its_sections(app: Application) -> laravel::Result<()> {
    let _http = client::fake();
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    app.get("/system-health").acting_as(&bob).await.assert_forbidden();
    app.get("/system-health")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("system-health/Index")
        .has_count("sections", 7)
        .equals("sections.0.title", "Health checks")
        .equals("sections.0.details.1.label", "Database")
        .equals("sections.0.details.1.value", "pgsql")
        .equals("sections.4.details.0.value", "pgsql")
        .equals("actions.0.name", "refresh")
        .has_count("actions", 1)
        .equals("sections.3.details.10.value", "7.1-fake");

    app.post("/system-health/refresh")
        .acting_as(&admin)
        .await
        .assert_redirect();

    let queue = queue::fake().only::<DeletePostgresRollbackCopies>();
    app.delete("/system-health/postgres-rollback-copy")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    queue.assert_nothing_pushed();
    app.delete("/system-health/postgres-rollback-copy")
        .acting_as(&admin)
        .await
        .assert_redirect();
    queue.assert_pushed::<DeletePostgresRollbackCopies>();
    Ok(())
}
