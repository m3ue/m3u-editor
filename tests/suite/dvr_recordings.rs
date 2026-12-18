//! DVR Recordings: the list (every user's for an admin), the recording's page, Retry,
//! Cancel, Generate NFO files, the download's checks and the deletes.

use app::jobs::{GenerateDvrNfo, PostProcessDvrRecording, StopDvrRecording};
use app::models::User;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, is_admin: bool, permissions: serde_json::Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn recording(
    user: &User,
    setting: i64,
    title: &str,
    status: &str,
    file_path: Option<&str>,
) -> laravel::Result<i64> {
    db::table("dvr_recordings")
        .insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id)
                .set("dvr_setting_id", setting)
                .set("status", status)
                .set("title", title)
                .set("subtitle", "Pilot")
                .set("scheduled_start", laravel::now().timestamp())
                .set("scheduled_end", laravel::now().timestamp())
                .set("duration_seconds", 3725)
                .set("file_path", file_path)
                .set("error_message", (status == "failed").then_some("Boom")),
            "id",
        )
        .await
}

#[laravel::test]
async fn recordings_are_listed_viewed_retried_and_deleted(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<PostProcessDvrRecording>()
        .only::<StopDvrRecording>()
        .only::<GenerateDvrNfo>();
    let _broadcasts = broadcast::fake();
    let admin = user("admin@example.com", true, json!([])).await?;
    let bob = user("bob@example.com", false, json!(["use_dvr"])).await?;
    let carol = user("carol@example.com", false, json!([])).await?;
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
                .set("storage_disk", "dvr"),
            "id",
        )
        .await?;
    let failed = recording(&bob, setting, "News", "failed", None).await?;
    let scheduled = recording(&bob, setting, "Late Show", "scheduled", None).await?;
    let completed = recording(&bob, setting, "Movie", "completed", Some("recordings/missing.ts")).await?;

    // Without the DVR permission there's no page
    app.get("/dvr-recordings").acting_as(&carol).await.assert_forbidden();

    // Scheduled before the rest; the failed one offers Retry, the scheduled one Cancel
    app.get("/dvr-recordings")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dvr-recordings/Index")
        // The stat cards: upcoming, recording now, the library and failed
        .equals("stats.0.value", "1")
        .equals("stats.1.value", "0")
        .equals("stats.1.description", "Nothing post processing")
        .equals("stats.2.value", "1")
        .equals("stats.3.value", "1")
        .has_count("table.rows", 3)
        .equals("table.rows.0.cells.title", "Late Show")
        .equals("table.rows.0.cells.playlist", "Provider")
        .equals("table.rows.0.cells.duration_seconds", "01:02:05")
        .equals("table.rows.0.actions.0", "delete")
        .equals("table.rows.0.actions.1", "view");
    app.get("/dvr-recordings?status=failed")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.status", "Failed")
        .equals("table.rows.0.cells.owner", "bob@example.com");

    app.get(format!("/dvr-recordings/{failed}"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("dvr-recordings/Show")
        .equals("recording.title", "News")
        .equals("recording.error_message", "Boom")
        .equals("recording.playlist", "Provider");

    app.post(format!("/dvr-recordings/{failed}/retry"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let (status, error): (String, Option<String>) = db::table("dvr_recordings")
        .select(["status", "error_message"])
        .filter(col("id").eq(failed))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((status.as_str(), error), ("post_processing", None));
    queue.assert_pushed_where::<PostProcessDvrRecording>(|job| job.recording_id == failed);

    // One that hasn't started is cancelled outright, with nothing to post-process
    app.post(format!("/dvr-recordings/{scheduled}/cancel"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    queue.assert_not_pushed::<StopDvrRecording>();
    let (status, cancelled): (String, bool) = db::table("dvr_recordings")
        .select(["status", "user_cancelled"])
        .filter(col("id").eq(scheduled))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((status.as_str(), cancelled), ("cancelled", true));

    // NFOs only for a recording with a file
    app.post("/dvr-recordings/nfo")
        .acting_as(&bob)
        .json(json!({"keys": [completed.to_string(), scheduled.to_string()]}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<GenerateDvrNfo>(|job| job.recording_id == completed);

    // A download is the owner's own, of a file on disk
    app.get(format!("/dvr-recordings/{completed}/download"))
        .acting_as(&admin)
        .await
        .assert_forbidden();
    app.get(format!("/dvr-recordings/{completed}/download"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.delete(format!("/dvr-recordings/{failed}?to=index"))
        .acting_as(&bob)
        .await
        .assert_redirect_to("/dvr-recordings");
    app.delete("/dvr-recordings")
        .acting_as(&admin)
        .json(json!({"keys": [scheduled.to_string()]}))
        .await
        .assert_redirect();
    let left: Vec<i64> = db::table("dvr_recordings").pluck("id").await?;
    assert_eq!(left, vec![completed]);
    Ok(())
}
