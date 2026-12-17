//! The dashboard's proxy card polls `/dashboard/proxy` so its streams and clients stay current:
//! the proxy's `/health`, for admins only.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn dashboard_proxy_user(admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Taylor")
                .set("email", format!("{}@example.com", laravel::str::uuid()))
                .set("password", "x")
                .set("is_admin", admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn the_proxy_card_reads_the_proxys_current_counts(app: Application) -> laravel::Result<()> {
    let _http = client::fake()
        .with("*githubusercontent*", client::response().body(String::new()))
        .with(
            "*/health*",
            client::response()
                .json(json!({ "version": "0.5.3", "active_streams": 2, "active_clients": 3, "uptime_seconds": 60 })),
        );

    let admin = dashboard_proxy_user(true).await?;
    app.get("/dashboard/proxy")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_json_path("online", true)
        .assert_json_path("active_streams", 2)
        .assert_json_path("active_clients", 3);

    let user = dashboard_proxy_user(false).await?;
    app.get("/dashboard/proxy").acting_as(&user).await.assert_not_found();
    Ok(())
}
