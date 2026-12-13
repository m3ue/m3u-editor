//! A user's table columns: saved per table, sent with every page, kept apart per user, and
//! reset back to the defaults.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn columns_are_saved_shared_and_reset(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let key = "ui:/playlists:table";

    app.put("/table-preferences")
        .acting_as(&alice)
        .json(json!({"key": key, "order": ["name", "id"], "shown": {"id": false}}))
        .await
        .assert_ok();
    // Saving again replaces the row rather than adding one
    app.put("/table-preferences")
        .acting_as(&alice)
        .json(json!({"key": key, "order": ["id", "name"], "shown": {"id": true}}))
        .await
        .assert_ok();
    let rows = db::table("table_column_preferences")
        .filter(col("user_id").eq(alice.id))
        .count()
        .await?;
    assert_eq!(rows, 1u64);

    app.get("/profile")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals(&format!("table_preferences.{key}.order"), json!(["id", "name"]))
        .equals(&format!("table_preferences.{key}.shown.id"), true);
    app.get("/profile")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table_preferences", json!({}));

    // Only the new UI's keys, not the old panel's
    app.put("/table-preferences")
        .acting_as(&alice)
        .json(json!({"key": "0123456789abcdef0123456789abcdef_columns", "order": []}))
        .await
        .assert_unprocessable();

    app.post("/table-preferences/reset")
        .acting_as(&alice)
        .json(json!({"key": key}))
        .await
        .assert_ok();
    let rows = db::table("table_column_preferences")
        .filter(col("user_id").eq(alice.id))
        .count()
        .await?;
    assert_eq!(rows, 0u64);
    Ok(())
}
