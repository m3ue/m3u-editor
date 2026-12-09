//! `GenerateEpgCache::cacheFailed()` for a failed rebuild: the cache marked as failed and the
//! owner notified.

use app::jobs::cache_failed;
use laravel::broadcast;
use laravel::db::{self, Values};
use laravel::testing::prelude::*;

#[laravel::test]
async fn fails_the_cache_and_notifies_the_owner(app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("uuid", laravel::str::uuid())
                .set("user_id", user_id)
                .set("status", "processing")
                .set("processing_phase", "cache")
                .set("is_cached", false)
                .set("cache_progress", 40),
            "id",
        )
        .await?;

    cache_failed(
        epg_id,
        &laravel::Error::msg("No such file or directory (os error 2)"),
        "UTC",
    )
    .await?;

    app.assert_database_has(
        "epgs",
        json!({
            "id": epg_id,
            "status": "failed",
            "is_cached": false,
            "cache_progress": 100,
            "processing_phase": null,
            "processing_started_at": null,
        }),
    )
    .await;
    app.assert_database_has(
        "notifications",
        json!({ "notifiable_type": "App\\Models\\User", "notifiable_id": user_id }),
    )
    .await;
    let sent = broadcasts.broadcast_named("Illuminate\\Notifications\\Events\\BroadcastNotificationCreated");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].payload["title"], json!("Error creating cache for \"Guide\""));

    Ok(())
}

#[laravel::test]
async fn skips_an_epg_deleted_meanwhile(_app: Application) -> laravel::Result<()> {
    let broadcasts = broadcast::fake();

    cache_failed(999_999, &laravel::Error::msg("gone"), "UTC").await?;

    assert!(
        broadcasts
            .broadcast_named("Illuminate\\Notifications\\Events\\BroadcastNotificationCreated")
            .is_empty()
    );
    Ok(())
}
