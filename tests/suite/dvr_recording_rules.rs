//! Recording Rules: the list, the create and edit form with its checks, the Enabled switch,
//! the upcoming airings preview and the deletes.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn a_recording_rule_is_created_edited_and_deleted(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com", json!(["use_dvr"])).await?;
    let eve = user("eve@example.com", json!(["use_dvr"])).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let setting: i64 = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("storage_disk", "dvr")
                .set("enabled", true),
            "id",
        )
        .await?;
    let channel: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", "News HD")
                .set("name", "News HD")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("import_batch_no", "rules"),
            "id",
        )
        .await?;

    app.get("/dvr-recording-rules/create")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dvr-recording-rules/Edit")
        .equals("form.values.type", "once")
        .equals("form.values.priority", 50)
        .equals("form.tabs.0.sections.0.fields.1.input.options.0.label", "Provider");

    // The channel search offers the setting's playlist's channels, sent the setting as the form
    // sends it: in a list (#2002)
    app.get(format!(
        "/dvr-recording-rules/channels?search=News&dvr_setting_id%5B%5D={setting}"
    ))
    .acting_as(&bob)
    .await
    .assert_ok()
    .assert_json_path("0.label", "News HD");

    // A series rule needs its title, and a channel must be the playlist's
    app.post("/dvr-recording-rules")
        .acting_as(&bob)
        .json(json!({"dvr_setting_id": setting.to_string(), "type": "series", "priority": 50}))
        .await
        .assert_invalid(&["series_title"]);
    app.post("/dvr-recording-rules")
        .acting_as(&eve)
        .json(json!({"dvr_setting_id": setting.to_string(), "type": "series", "series_title": "News", "priority": 50}))
        .await
        .assert_invalid(&["dvr_setting_id"]);
    app.post("/dvr-recording-rules")
        .acting_as(&bob)
        .json(json!({"dvr_setting_id": setting.to_string(), "type": "manual", "manual_start": "2030-01-02T10:00", "manual_end": "2030-01-02T09:00", "channel_id": [channel.to_string()], "priority": 50}))
        .await
        .assert_invalid(&["manual_end"]);
    // A manual rule records its channel, so it needs one
    app.post("/dvr-recording-rules")
        .acting_as(&bob)
        .json(json!({"dvr_setting_id": setting.to_string(), "type": "manual", "manual_start": "2030-01-02T09:00", "manual_end": "2030-01-02T10:00", "channel_id": [], "priority": 50}))
        .await
        .assert_invalid(&["channel_id"]);

    app.post("/dvr-recording-rules")
        .acting_as(&bob)
        .json(json!({
            "enabled": false,
            "dvr_setting_id": setting.to_string(),
            "type": "series",
            "series_title": "Evening News",
            "series_mode": "new_flag",
            "channel_id": [channel.to_string()],
            "start_early_seconds_amount": 2,
            "start_early_seconds_unit": "min",
            "start_early_seconds_direction": "trim",
            "priority": 60,
        }))
        .await
        .assert_redirect_to("/dvr-recording-rules");
    let (rule, mode, new_only, start, key): (i64, String, bool, Option<i32>, Option<String>) =
        db::table("dvr_recording_rules")
            .select(["id", "series_mode", "new_only", "start_early_seconds", "series_key"])
            .filter(col("series_title").eq("Evening News"))
            .first()
            .await?
            .or_abort(404)?;
    assert_eq!((mode.as_str(), new_only, start), ("new_flag", true, Some(-120)));
    assert_eq!(key, Some(format!("setting:{setting}|title:evening news")));

    app.get("/dvr-recording-rules")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dvr-recording-rules/Index")
        .equals("table.rows.0.cells.series_title", "Evening News")
        .equals("table.rows.0.cells.channel", "News HD")
        .equals("table.rows.0.cells.playlist", "Provider")
        .equals("table.rows.0.cells.series_mode", "New Episodes Only")
        .equals("table.rows.0.cells.enabled", false);
    app.get("/dvr-recording-rules")
        .acting_as(&eve)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("/dvr-recording-rules/{rule}/edit"))
        .acting_as(&eve)
        .await
        .assert_not_found();

    app.get(format!("/dvr-recording-rules/{rule}/edit"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.channel_id.0", channel.to_string())
        .equals("form.values.start_early_seconds_amount", 2)
        .equals("form.values.start_early_seconds_direction", "trim");

    // With nothing in the guide there's nothing upcoming
    app.get(format!(
        "/dvr-recording-rules/airings?type=series&series_title=Evening%20News&dvr_setting_id={setting}"
    ))
    .acting_as(&bob)
    .await
    .assert_ok()
    .assert_json_path(
        "notice",
        "No upcoming airings found for this series in the next 14 days.",
    );

    app.put(format!("/dvr-recording-rules/{rule}"))
        .acting_as(&bob)
        .json(json!({
            "enabled": false,
            "dvr_setting_id": setting.to_string(),
            "type": "series",
            "series_title": "Evening News",
            "series_mode": "all",
            "channel_id": [],
            "priority": 40,
        }))
        .await
        .assert_redirect();
    let (priority, channel_id, new_only): (i16, Option<i64>, bool) = db::table("dvr_recording_rules")
        .select(["priority", "channel_id", "new_only"])
        .filter(col("id").eq(rule))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((priority, channel_id, new_only), (40, None, false));

    app.put(format!("/dvr-recording-rules/{rule}/flags"))
        .acting_as(&bob)
        .json(json!({"enabled": true}))
        .await
        .assert_redirect();
    let enabled: Option<bool> = db::table("dvr_recording_rules")
        .filter(col("id").eq(rule))
        .value("enabled")
        .await?;
    assert_eq!(enabled, Some(true));

    app.delete(format!("/dvr-recording-rules/{rule}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete("/dvr-recording-rules")
        .acting_as(&bob)
        .json(json!({"keys": [rule.to_string()]}))
        .await
        .assert_redirect();
    assert!(!db::table("dvr_recording_rules").exists().await?);
    Ok(())
}
