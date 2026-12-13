//! The header's bell: the user's notifications, newest first, marked read, dismissed and cleared.

use app::models::User;
use app::notifications::Notification;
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
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn listing_reading_and_clearing_notifications(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    Notification::success()
        .title("Sync complete")
        .body("<b>Provider</b> synced.")
        .send_to_database(alice.id)
        .await?;
    Notification::danger()
        .title("Sync failed")
        .send_to_database(alice.id)
        .await?;
    Notification::info().title("Bob's").send_to_database(bob.id).await?;

    let feed = app.get("/notifications").acting_as(&alice).await.assert_ok().json();
    assert_eq!(feed["unread"], json!(2));
    assert_eq!(feed["items"].as_array().unwrap().len(), 2);
    let synced = feed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["title"] == "Sync complete")
        .unwrap()
        .clone();
    // The body's markup is left out
    assert_eq!(synced["body"], json!("Provider synced."));
    assert_eq!(synced["status"], json!("success"));
    let id = synced["id"].as_str().unwrap().to_owned();

    // Someone else's can't be touched
    app.post(format!("/notifications/{id}/read"))
        .acting_as(&bob)
        .await
        .assert_ok();
    let feed = app.get("/notifications").acting_as(&alice).await.json();
    assert_eq!(feed["unread"], json!(2));

    let feed = app
        .post(format!("/notifications/{id}/read"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(feed["unread"], json!(1));
    let feed = app.post("/notifications/read").acting_as(&alice).await.json();
    assert_eq!(feed["unread"], json!(0));

    let feed = app
        .delete(format!("/notifications/{id}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .json();
    assert_eq!(feed["items"].as_array().unwrap().len(), 1);
    let feed = app.delete("/notifications").acting_as(&alice).await.json();
    assert_eq!(feed["items"], json!([]));
    // Bob's are kept
    let feed = app.get("/notifications").acting_as(&bob).await.json();
    assert_eq!(feed["unread"], json!(1));
    Ok(())
}
