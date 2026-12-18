//! A source's sync history: its Sync Runs with the phase timeline, and its Sync Logs with
//! the items each sync added and removed, and their deletes.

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
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn playlist(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await
}

#[laravel::test]
async fn sync_runs_show_their_phases(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist(&alice, "News").await?;
    let started: laravel::time::Timestamp = "2026-12-01T10:00:00Z".parse().expect("instant");
    let finished: laravel::time::Timestamp = "2026-12-01T10:02:13Z".parse().expect("instant");
    let run: i64 = db::table("sync_runs")
        .insert_get_id(
            Values::new()
                .set("playlist_id", source)
                .set("user_id", alice.id)
                .set("trigger", "full_sync")
                .set("status", "completed")
                .set("phases", json!(["import", "find_replace", "sync_completed"]))
                .set(
                    "phase_statuses",
                    json!({
                        "import": {"status": "completed", "at": "2026-12-01T10:01:05+00:00"},
                        "find_replace": {"status": "skipped", "at": "2026-12-01T10:01:05+00:00"},
                        "sync_completed": {"status": "completed", "at": "2026-12-01T10:02:13+00:00"},
                    }),
                )
                .set("current_phase", "sync_completed")
                .set("context", json!({}))
                .set("started_at", started)
                .set("finished_at", finished)
                .set("created_at", started)
                .set("updated_at", finished),
            "id",
        )
        .await?;

    app.get(format!("/playlists/{source}/sync-runs"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/SyncList")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.duration", "2m 13s")
        .equals("table.rows.0.cells.current_phase", "Sync Completed");
    app.get(format!("/playlists/{source}/sync-runs/{run}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/SyncRun")
        .has_count("timeline", 3)
        .equals("timeline.0.duration", "1m 5s")
        .equals("timeline.0.seconds", 65)
        .equals("stats.0.value", "Completed")
        .equals("stats.1.value", "2m 13s")
        .equals("stats.2.value", "2 / 3")
        .equals("stats.2.description", "1 skipped")
        .equals("stats.3.value", "Full Sync")
        .equals("timeline.1.status", "skipped")
        .equals("timeline.1.duration", "0s")
        .equals("timeline.2.label", "Sync Completed")
        .equals("running", false);

    // Someone else's source isn't theirs to see or delete
    app.get(format!("/playlists/{source}/sync-runs/{run}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.delete(format!("/playlists/{source}/sync-runs"))
        .acting_as(&alice)
        .json(json!({"keys": [run.to_string()]}))
        .await
        .assert_redirect();
    assert!(!db::table("sync_runs").filter(col("id").eq(run)).exists().await?);
    Ok(())
}

#[laravel::test]
async fn sync_logs_list_what_each_sync_changed(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "News").await?;
    let status: i64 = db::table("playlist_sync_statuses")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("user_id", alice.id)
                .set("playlist_id", source)
                .set("sync_stats", json!({"time_rounded": 12.5, "message": "Done"}))
                .set("created_at", laravel::now()),
            "id",
        )
        .await?;
    for (name, kind, change, content_type) in [
        ("CNN", "channel", "added", "live"),
        ("Heat", "channel", "added", "vod"),
        ("Sports", "group", "removed", "live"),
    ] {
        db::table("playlist_sync_status_logs")
            .insert(
                Values::new()
                    .set("name", name)
                    .set("user_id", alice.id)
                    .set("playlist_id", source)
                    .set("playlist_sync_status_id", status)
                    .set("type", kind)
                    .set("status", change)
                    .set("content_type", content_type)
                    .set("meta", json!({"title": name, "stream_id": 7})),
            )
            .await?;
    }

    app.get(format!("/playlists/{source}/playlist-sync-statuses"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/SyncList")
        .equals("table.rows.0.cells.status", "success")
        .equals("table.rows.0.cells.added_channels_count", 2)
        .equals("table.rows.0.cells.removed_groups_count", 1);

    app.get(format!("/playlists/{source}/playlist-sync-statuses/{status}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlists/SyncStatus")
        .equals("breadcrumbs.0.href", format!("/playlists/{source}"))
        .equals("breadcrumbs.1.title", "Sync Logs")
        .equals(
            "breadcrumbs.1.href",
            format!("/playlists/{source}/playlist-sync-statuses"),
        )
        // A row opens its details: the fields worth knowing, not the item's whole record
        .equals("table.record_action", "details")
        .equals(
            "table.rows.0.overrides.details.fields.0.input.facts.0.label",
            "Stream ID",
        )
        .equals("table.rows.0.overrides.details.fields.0.input.facts.0.value", "7")
        .has_count("table.rows.0.overrides.details.fields.0.input.facts", 1)
        .equals("details.1.value", "12.5")
        .equals("table.active_tab", "added_channels")
        .equals("table.tabs.0.badge", 2)
        .equals("table.tabs.3.badge", 1)
        .has_count("table.rows", 2);
    // The content type narrows the rows and the tab counts
    app.get(format!(
        "/playlists/{source}/playlist-sync-statuses/{status}?content_type=vod"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_inertia()
    .equals("table.tabs.0.badge", 1)
    .has_count("table.rows", 1)
    .equals("table.rows.0.cells.name", "Heat");
    app.get(format!(
        "/playlists/{source}/playlist-sync-statuses/{status}?activeTab=removed_groups"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_inertia()
    .has_count("table.rows", 1)
    .equals("table.rows.0.cells.name", "Sports");

    // Deleting a log takes its items with it
    app.delete(format!("/playlists/{source}/playlist-sync-statuses/{status}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert!(
        !db::table("playlist_sync_status_logs")
            .filter(col("playlist_sync_status_id").eq(status))
            .exists()
            .await?
    );
    Ok(())
}
