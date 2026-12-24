//! Channel Scrubbers: the list, the create and edit form, Run Now, Cancel and the Recurring
//! switch, the scrubber's page with its run logs, a log's dead channels and the deletes.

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
                .set("permissions", json!(["use_scrubber"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn a_channel_scrubber_is_created_run_and_deleted(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let eve = user("eve@example.com").await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;

    app.get("/channel-scrubbers/create")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channel-scrubbers/Edit")
        .equals("form.values.check_method", "http")
        .equals("form.values.probe_timeout", 10);

    // The playlist must be the user's, and the timeout within 3 to 30 seconds
    app.post("/channel-scrubbers")
        .acting_as(&eve)
        .json(json!({"name": "Dead links", "playlist_id": playlist.to_string(), "check_method": "http", "probe_timeout": 10}))
        .await
        .assert_invalid(&["playlist_id"]);
    app.post("/channel-scrubbers")
        .acting_as(&bob)
        .json(json!({"name": "Dead links", "playlist_id": playlist.to_string(), "check_method": "http", "probe_timeout": 60}))
        .await
        .assert_invalid(&["probe_timeout"]);

    app.post("/channel-scrubbers")
        .acting_as(&bob)
        .json(json!({
            "name": "Dead links",
            "playlist_id": playlist.to_string(),
            "check_method": "ffprobe",
            "probe_timeout": 15,
            "scan_scope": "all",
            "disable_dead": false,
        }))
        .await
        .assert_redirect_to("/channel-scrubbers");
    let (scrubber, status, method, enable_live, protect, scan_all, save_stats): (
        i64,
        String,
        String,
        bool,
        bool,
        bool,
        bool,
    ) = db::table("channel_scrubbers")
        .select([
            "id",
            "status",
            "check_method",
            "enable_live",
            "protect_failover_channels",
            "scan_all",
            "save_stream_stats",
        ])
        .filter(col("name").eq("Dead links"))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(
        (
            status.as_str(),
            method.as_str(),
            enable_live,
            protect,
            scan_all,
            save_stats
        ),
        ("processing", "ffprobe", false, true, true, false)
    );

    app.get("/channel-scrubbers")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channel-scrubbers/Index")
        .equals("table.rows.0.cells.name", "Dead links")
        .equals("table.rows.0.cells.status", "Processing")
        .equals("table.rows.0.cells.playlist", "Provider")
        .equals("table.rows.0.cells.check_method", "FFPROBE")
        .equals("table.rows.0.actions.3", "cancel");
    app.get("/channel-scrubbers")
        .acting_as(&eve)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("/channel-scrubbers/{scrubber}/edit"))
        .acting_as(&eve)
        .await
        .assert_not_found();

    app.post(format!("/channel-scrubbers/{scrubber}/cancel"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let status: Option<String> = db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .value("status")
        .await?;
    assert_eq!(status.as_deref(), Some("cancelled"));
    app.post(format!("/channel-scrubbers/{scrubber}/run"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    let status: Option<String> = db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .value("status")
        .await?;
    assert_eq!(status.as_deref(), Some("processing"));

    app.put(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&bob)
        .json(json!({
            "name": "Dead links 2",
            "playlist_id": playlist.to_string(),
            "check_method": "http",
            "probe_timeout": 5,
            "scan_scope": "enabled",
        }))
        .await
        .assert_redirect();
    let (name, timeout, disable_dead, scan_all): (String, i16, bool, bool) = db::table("channel_scrubbers")
        .select(["name", "probe_timeout", "disable_dead", "scan_all"])
        .filter(col("id").eq(scrubber))
        .first()
        .await?
        .or_abort(404)?;
    // A switch the form didn't send keeps its stored value
    assert_eq!(
        (name.as_str(), timeout, disable_dead, scan_all),
        ("Dead links 2", 5, false, false)
    );

    app.put(format!("/channel-scrubbers/{scrubber}/flags"))
        .acting_as(&bob)
        .json(json!({"recurring": true}))
        .await
        .assert_redirect();
    let recurring: Option<bool> = db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .value("recurring")
        .await?;
    assert_eq!(recurring, Some(true));

    // A run's log and its dead channels
    let log: i64 = db::table("channel_scrubber_logs")
        .insert_get_id(
            Values::new()
                .set("channel_scrubber_id", scrubber)
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("status", "completed")
                .set("channel_count", 10)
                .set("dead_count", 1)
                .set("runtime", 75.0)
                .set("created_at", laravel::now()),
            "id",
        )
        .await?;
    db::table("channel_scrubber_log_channels")
        .insert(
            Values::new()
                .set("channel_scrubber_log_id", log)
                .set("title", "News HD")
                .set("url", "http://provider.test/live/1.ts"),
        )
        .await?;
    app.get(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channel-scrubbers/Show")
        .equals("details.0.value", "Dead links 2")
        .equals("table.rows.0.cells.status", "completed")
        .equals("table.rows.0.cells.runtime", "00:01:15");
    app.get(format!("/channel-scrubbers/{scrubber}/channel-scrubber-logs/{log}"))
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("channel-scrubbers/Log")
        .equals("table.rows.0.cells.title", "News HD");
    app.get(format!("/channel-scrubbers/{scrubber}/channel-scrubber-logs/{log}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!(
        "/channel-scrubbers/{scrubber}/channel-scrubber-logs/{log}?to=index"
    ))
    .acting_as(&bob)
    .await
    .assert_redirect_to(format!("/channel-scrubbers/{scrubber}"));
    assert_eq!(db::table("channel_scrubber_logs").count().await?, 0);

    app.delete(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(db::table("channel_scrubbers").count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn a_scrubber_scans_failovers_and_resets_its_recovery_retries(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id),
            "id",
        )
        .await?;

    app.post("/channel-scrubbers")
        .acting_as(&bob)
        .json(json!({"name": "Odd", "playlist_id": playlist.to_string(), "check_method": "http", "probe_timeout": 10, "scan_scope": "some"}))
        .await
        .assert_invalid(&["scan_scope"]);
    app.post("/channel-scrubbers")
        .acting_as(&bob)
        .json(json!({
            "name": "In use",
            "playlist_id": playlist.to_string(),
            "check_method": "ffprobe",
            "save_stream_stats": true,
            "probe_timeout": 10,
            "scan_scope": "failovers",
        }))
        .await
        .assert_redirect_to("/channel-scrubbers");
    let (scrubber, scan_all, scan_failovers, save_stats): (i64, bool, bool, bool) = db::table("channel_scrubbers")
        .select(["id", "scan_all", "scan_failovers", "save_stream_stats"])
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((scan_all, scan_failovers, save_stats), (false, true, true));
    app.get(format!("/channel-scrubbers/{scrubber}/edit"))
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("form.values.scan_scope", "failovers")
        .equals("form.values.save_stream_stats", true);

    // The retries start with the scope, and a save that keeps the scope keeps them
    let reset_since = |at: &'static str| async move {
        db::table("channel_scrubbers")
            .filter(col("id").eq(scrubber) & col("recovery_reset_at").ge(db::raw!("{at}::timestamp")))
            .count()
            .await
    };
    assert_eq!(reset_since("2026-01-01 00:00:00").await?, 1);
    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .update(Values::new().set("recovery_reset_at", db::raw!("'2000-01-01 00:00:00'::timestamp")))
        .await?;
    app.put(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&bob)
        .json(json!({"name": "In use", "playlist_id": playlist.to_string(), "check_method": "ffprobe", "probe_timeout": 10, "scan_scope": "failovers"}))
        .await
        .assert_redirect();
    assert_eq!(reset_since("2026-01-01 00:00:00").await?, 0);

    // Not while it runs: the reset would change the channels the run checks
    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .update(Values::new().set("processing", true))
        .await?;
    app.post(format!("/channel-scrubbers/{scrubber}/reset-recovery"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(reset_since("2026-01-01 00:00:00").await?, 0);

    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber))
        .update(Values::new().set("processing", false).set("status", "completed"))
        .await?;
    app.get(format!("/channel-scrubbers/{scrubber}"))
        .acting_as(&bob)
        .await
        .assert_inertia()
        .equals("actions.1.name", "reset_recovery")
        .equals("actions.1.disabled", false);
    app.post(format!("/channel-scrubbers/{scrubber}/reset-recovery"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(reset_since("2026-01-01 00:00:00").await?, 1);

    let eve = user("eve@example.com").await?;
    app.post(format!("/channel-scrubbers/{scrubber}/reset-recovery"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    Ok(())
}
