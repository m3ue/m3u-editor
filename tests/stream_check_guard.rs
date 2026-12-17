//! Stream checks on private addresses (GHSA-6r5g-cm2r-vp39): only an admin's checks reach
//! them, unless `ALLOW_PRIVATE_STREAM_CHECKS` lets everyone's.

use app::models::{OutputUser, User};
use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_sanctum::HasApiTokens;

async fn stream_check_user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn stream_check_bearer(user: &User) -> laravel::Result<String> {
    let owner = OutputUser::query().find(user.id).await?.or_abort(404)?;
    let token = owner
        .create_token("api".to_owned())
        .abilities(vec!["*".to_owned()])
        .await?;
    Ok(format!("Bearer {}", token.plain_text_token))
}

async fn stream_check_channel(user: &User, url: &str) -> laravel::Result<i64> {
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id)
                .set("url", "https://example.com/list.m3u")
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "One")
                .set("name", "One")
                .set("url", url)
                .set("user_id", user.id)
                .set("playlist_id", playlist),
            "id",
        )
        .await
}

#[laravel::test]
async fn a_users_availability_check_reaches_only_public_addresses(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", client::response().status(200));
    let user = stream_check_user("user@example.com", false).await?;
    let bearer = stream_check_bearer(&user).await?;

    let private = stream_check_channel(&user, "http://127.0.0.1:6379/").await?;
    app.get(format!("/channel/{private}/availability"))
        .header("Authorization", &bearer)
        .header("Accept", "application/json")
        .await
        .assert_ok()
        .assert_json_path("data.available", false)
        .assert_json_path("data.error", "URL host 127.0.0.1 resolves to a private/reserved IP.");
    http.assert_nothing_sent();

    let public = stream_check_channel(&user, "http://8.8.8.8/one.ts").await?;
    app.get(format!("/channel/{public}/availability"))
        .header("Authorization", &bearer)
        .header("Accept", "application/json")
        .await
        .assert_ok()
        .assert_json_path("data.available", true)
        .assert_json_path("data.http_status", 200);
    http.assert_sent_count(1);
    Ok(())
}

#[laravel::test]
async fn an_admins_availability_check_reaches_the_local_network(app: Application) -> laravel::Result<()> {
    let http = client::fake().with("*", client::response().status(200));
    let admin = stream_check_user("admin@example.com", true).await?;
    let bearer = stream_check_bearer(&admin).await?;

    let tuner = stream_check_channel(&admin, "http://192.168.1.20:5004/auto/v1").await?;
    app.get(format!("/channel/{tuner}/availability"))
        .header("Authorization", &bearer)
        .header("Accept", "application/json")
        .await
        .assert_ok()
        .assert_json_path("data.available", true);
    http.assert_sent_count(1);
    Ok(())
}
