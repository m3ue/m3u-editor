//! The header's WAN address: shown while General's "Output WAN address in menu" is on, looked up
//! from the first service that answers and cached for an hour.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user() -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Taylor")
                .set("email", "taylor@example.com")
                .set("password", "x")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn show_wan_address(on: bool) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general"))
        .filter(col("name").eq("output_wan_address"))
        .update(Values::new().set("payload", laravel::db::Json(json!(on))))
        .await?;
    Ok(())
}

/// The address services asked so far (the dashboard asks GitHub for versions too).
fn lookups(http: &client::HttpFake) -> usize {
    http.sent()
        .iter()
        .filter(|request| !request.url().contains("githubusercontent"))
        .count()
}

#[laravel::test]
async fn the_header_shows_the_wan_address_while_the_setting_is_on(app: Application) -> laravel::Result<()> {
    let user = user().await?;
    laravel::cache::forget("rust:external_ip").await?;
    let http = client::fake()
        .with("api.ipify.org*", client::response().status(500))
        .with("icanhazip.com*", client::response().body("203.0.113.7\n".to_owned()));

    show_wan_address(false).await?;
    app.get("/")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("wan_address", false);
    app.get("/external-ip").acting_as(&user).await.assert_not_found();

    show_wan_address(true).await?;
    app.get("/")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("wan_address", true);
    app.get("/external-ip")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("ip", "203.0.113.7");
    // Cached: a second look doesn't ask again
    app.get("/external-ip").acting_as(&user).await.assert_ok();
    assert_eq!(lookups(&http), 2);

    // Refresh looks it up again
    app.post("/external-ip/refresh")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("ip", "203.0.113.7");
    assert_eq!(lookups(&http), 4);
    Ok(())
}
