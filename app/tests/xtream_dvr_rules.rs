//! The Xtream API's DVR series rules (`update_dvr_series_rule`).

use std::sync::{Arc, Mutex};

use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

#[laravel::test]
async fn an_update_writes_only_the_fields_it_carries(app: Application) -> laravel::Result<()> {
    let now = laravel::now();
    let owner = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.com")
            .set("password", "unused")
            .set("created_at", now.clone())
            .set("updated_at", now),
    )
    .await?;
    let uuid = laravel::str::uuid();
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", uuid)
            .set("user_id", owner),
    )
    .await?;
    let setting = insert(
        "dvr_settings",
        Values::new()
            .set("playlist_id", playlist)
            .set("user_id", owner)
            .set("enabled", true),
    )
    .await?;
    let rule = insert(
        "dvr_recording_rules",
        Values::new()
            .set("user_id", owner)
            .set("dvr_setting_id", setting)
            .set("type", "series")
            .set("series_title", "Owner Daily")
            .set("keep_last", 4)
            .set("priority", 12),
    )
    .await?;

    // The rule's UPDATEs, to see which columns a write sends
    let updates = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&updates);
    db::listen(move |query| {
        if query.sql.starts_with("update \"dvr_recording_rules\"") {
            recorded.lock().expect("the updates").push(query.sql.clone());
        }
    });

    let response = app
        .get(format!(
            "/player_api.php?username=owner&password={uuid}&action=update_dvr_series_rule&rule_id={rule}&priority=47"
        ))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["success"], serde_json::json!(true));

    // A priority-only edit leaves keep_last to whatever saved it last, as Eloquent's dirty save
    // did, so a concurrent keep_last edit isn't reverted (#1925)
    let updates = updates.lock().expect("the updates").clone();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].contains("\"priority\""), "{}", updates[0]);
    assert!(!updates[0].contains("\"keep_last\""), "{}", updates[0]);
    let (keep_last, priority): (Option<i16>, i16) = db::table("dvr_recording_rules")
        .select(["keep_last", "priority"])
        .filter(col("id").eq(rule))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((keep_last, priority), (Some(4), 47));
    Ok(())
}
