//! The pages a user can't open, shared to every page for the sidebar (`unavailable_pages`), and
//! the error page a refused one answers with.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", admin)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

fn listed(pages: &Value, href: &str) -> bool {
    pages
        .as_array()
        .is_some_and(|pages| pages.iter().any(|page| page == href))
}

#[laravel::test]
async fn the_sidebar_leaves_out_the_pages_a_user_cant_open(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com", false).await?;
    let admin = user("admin@example.com", true).await?;

    // Sports is off with both of its providers, for everyone
    let response = app.get("/").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.satisfies("unavailable_pages", |pages: Value| {
        [
            "/sports-games",
            "/log-viewer",
            "/system-health",
            "/media-server-integrations",
            "/assets",
        ]
        .iter()
        .all(|href| listed(&pages, href))
            && !listed(&pages, "/channels")
    });
    let response = app.get("/").acting_as(&admin).await;
    response
        .assert_ok()
        .assert_inertia()
        .satisfies("unavailable_pages", |pages: Value| {
            listed(&pages, "/sports-games")
                && !listed(&pages, "/log-viewer")
                && !listed(&pages, "/system-health")
                && !listed(&pages, "/media-server-integrations")
                && !listed(&pages, "/assets")
        });

    // A page opened anyway answers with the error page, its status in `error`
    app.get("/sports-games")
        .acting_as(&bob)
        .await
        .assert_forbidden()
        .assert_inertia()
        .component("Error")
        .equals("error.status", 403);
    Ok(())
}
