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

/// The test app's `discard` broadcaster grants nothing, so this only shows the route is there and
/// refuses another user's channel and channels that aren't registered.
#[laravel::test]
async fn refusing_channels_that_arent_the_users(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    for channel in [
        format!("private-App.Models.User.{}", alice.id),
        "private-unknown.1".to_owned(),
    ] {
        app.post("/broadcasting/auth")
            .acting_as(&bob)
            .json(json!({"socket_id": "1234.5678", "channel_name": channel}))
            .await
            .assert_forbidden();
    }
    // Guests aren't authorized
    app.post("/broadcasting/auth")
        .json(json!({"socket_id": "1234.5678", "channel_name": format!("private-App.Models.User.{}", alice.id)}))
        .await
        .assert_forbidden();
    Ok(())
}

#[laravel::test]
async fn suppressing_success_notifications_keeps_the_others(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    app::support::settings::GeneralSettings::save(vec![("suppress_success_notifications".into(), json!(true))]).await?;

    Notification::success().title("Synced").send_to(alice.id).await?;
    Notification::info().title("Started").send_to(alice.id).await?;
    Notification::danger().title("Failed").send_to(alice.id).await?;
    Notification::warning().title("Slow").send_to(alice.id).await?;

    let mut titles: Vec<String> = db::table("notifications")
        .select([db::raw!("data::json->>'title'").alias("title")])
        .filter(col("notifiable_id").eq(alice.id))
        .pluck("title")
        .await?;
    titles.sort();
    assert_eq!(titles, ["Failed", "Slow"]);
    Ok(())
}
