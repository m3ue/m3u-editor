//! Cached Downloads: the listing and its stats, scoped to the user's own files, and the Keep,
//! Cancel and delete actions.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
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

async fn caching_enabled() -> laravel::Result<()> {
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "enable_cache")
                    .set("payload", db::raw!("'true'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

async fn file(owner: &User, title: &str, status: &str, managed_by: Option<&str>, size: i64) -> laravel::Result<i64> {
    db::table("cached_content_files")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", owner.id)
                .set("cacheable_type", "App\\Models\\Channel")
                .set(
                    "cacheable_id",
                    title.len() as i64 * 100 + i64::from(title.as_bytes()[0]),
                )
                .set("content_type", "movie")
                .set("content_fingerprint", title)
                .set("title", title)
                .set("status", status)
                .set("managed_by", managed_by)
                .set("file_size_bytes", size)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await
}

async fn exists(id: i64) -> laravel::Result<bool> {
    Ok(db::table("cached_content_files")
        .filter(col("id").eq(id))
        .count()
        .await?
        > 0)
}

#[laravel::test]
async fn the_listing_shows_the_users_files_and_their_stats(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let alice = user("alice@example.com", false).await?;
    file(&alice, "Heat", "completed", None, 1_073_741_824).await?;
    file(&alice, "Ronin", "completed", Some("dynamic_group"), 536_870_912).await?;
    file(&alice, "Thief", "failed", None, 0).await?;
    file(&admin, "Collateral", "downloading", None, 0).await?;

    // Caching off in Settings: the page is closed
    app.get("/cached-downloads").acting_as(&alice).await.assert_forbidden();
    caching_enabled().await?;

    app.get("/cached-downloads")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("cached-downloads/Index")
        .equals("table.pagination.total", 3)
        .equals("stats.0.value", "2")
        .equals("stats.1.value", "1.5 GB")
        .equals("stats.3.value", "1")
        .equals("table.poll", 60);
    app.get("/cached-downloads?status=failed")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.title", "Thief")
        .equals("table.rows.0.cells.status", "Failed");
    // An admin sees every user's, and polls while one downloads
    app.get("/cached-downloads")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 4)
        .equals("stats.2.value", "1")
        .equals("table.poll", 5);
    Ok(())
}

#[laravel::test]
async fn keep_cancel_and_delete_act_on_the_users_own_files(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let alice = user("alice@example.com", false).await?;
    caching_enabled().await?;
    let auto = file(&alice, "Ronin", "completed", Some("dynamic_group"), 10).await?;
    let pending = file(&alice, "Thief", "pending", None, 0).await?;
    let done = file(&alice, "Heat", "completed", None, 10).await?;
    let theirs = file(&admin, "Collateral", "completed", None, 10).await?;

    app.post(format!("/cached-downloads/{auto}/keep"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    let managed_by: Option<String> = db::table("cached_content_files")
        .filter(col("id").eq(auto))
        .value::<Option<String>>("managed_by")
        .await?
        .flatten();
    assert_eq!(managed_by, None);

    // Cancel skips what isn't in flight
    app.post("/cached-downloads/cancel")
        .acting_as(&alice)
        .json(json!({"keys": [pending.to_string(), done.to_string()]}))
        .await
        .assert_redirect();
    assert!(!exists(pending).await?);
    assert!(exists(done).await?);

    // Someone else's file is out of reach, alone or in a selection
    app.delete(format!("/cached-downloads/{theirs}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.delete("/cached-downloads")
        .acting_as(&alice)
        .json(json!({"keys": [done.to_string(), theirs.to_string()]}))
        .await
        .assert_redirect();
    assert!(!exists(done).await?);
    assert!(exists(theirs).await?);
    Ok(())
}
