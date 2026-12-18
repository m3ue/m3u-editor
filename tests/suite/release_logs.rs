//! Release Logs: only a user allowed to view them can open the page or refresh it.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn release_logs_need_their_permission(app: Application) -> laravel::Result<()> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "bob")
                .set("email", "bob@example.com")
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let bob = User::query().filter(col("id").eq(id)).first().await?.or_abort(404)?;
    app.get("/release-logs").acting_as(&bob).await.assert_forbidden();
    app.post("/release-logs/refresh")
        .acting_as(&bob)
        .await
        .assert_forbidden();
    app.get("/release-logs").await.assert_redirect_to("/login");
    Ok(())
}
