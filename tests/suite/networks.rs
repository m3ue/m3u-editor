//! Networks: the list, the create and edit form with its channel projection, the Enabled
//! switch stopping a broadcast, Generate Schedule, Start Broadcast, the logo bulk action and the
//! delete.

use app::jobs::{ControlNetworkBroadcast, GenerateNetworkSchedule};
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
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

async fn media_server(owner: &User) -> laravel::Result<i64> {
    db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Jellyfin")
                .set("type", "jellyfin")
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn network_playlist(owner: &User) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "My Networks")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id)
                .set("is_network_playlist", true),
            "id",
        )
        .await
}

#[laravel::test]
async fn a_network_is_created_edited_and_deleted(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let bob = user("bob@example.com", json!(["use_integrations"])).await?;
    let carol = user("carol@example.com", json!([])).await?;
    let server = media_server(&alice).await?;
    let theirs = media_server(&bob).await?;
    let output = network_playlist(&alice).await?;

    app.get("/networks").acting_as(&carol).await.assert_forbidden();
    app.get("/networks/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("networks/Edit")
        .equals("form.values.schedule_type", "sequential")
        .equals("form.values.loop_content", true);

    // Someone else's media server, and a gap out of range
    app.post("/networks")
        .acting_as(&alice)
        .json(json!({"media_server_integration_id": server.to_string(), "name": "Classics", "schedule_type": "manual", "schedule_gap_seconds": 4000}))
        .await
        .assert_invalid(&["schedule_gap_seconds"]);
    app.post("/networks")
        .acting_as(&alice)
        .json(json!({"media_server_integration_id": theirs.to_string(), "name": "Classics", "schedule_type": "manual"}))
        .await
        .assert_invalid(&["media_server_integration_id"]);
    app.post("/networks")
        .acting_as(&alice)
        .json(json!({
            "media_server_integration_id": server.to_string(),
            "name": "Classics",
            "channel_number": 100,
            "schedule_type": "shuffle",
            "network_playlist_id": output.to_string(),
            "enabled": true,
            "broadcast_enabled": false,
        }))
        .await
        .assert_redirect();
    let id: i64 = db::table("networks")
        .filter(col("user_id").eq(alice.id))
        .value("id")
        .await?
        .or_abort(404)?;

    // Its channel and group on the output playlist (`NetworkChannelSyncService`)
    let (group, number, stream_id): (Option<String>, Option<i32>, Option<String>) = db::table("channels")
        .select(["group", "channel", "stream_id"])
        .filter(col("network_id").eq(id) & col("playlist_id").eq(output))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(group.as_deref(), Some("Networks"));
    assert_eq!(number, Some(100));
    assert_eq!(stream_id, Some(format!("network-{id}")));

    app.get(format!("/networks/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/networks/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.name", "Classics")
        .equals("form.values.network_playlist_id", output.to_string())
        .equals("form.values.schedule_info", "No programmes - generate schedule first");
    app.get("/networks")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("networks/Index")
        .equals("table.rows.0.cells.schedule_type", "Shuffle")
        .equals("table.rows.0.cells.broadcast", "Disabled")
        .equals("table.rows.0.cells.media_server", "Jellyfin");

    // A new group name moves the channel to a new group, pruning the empty one
    app.put(format!("/networks/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "Classics TV", "group_name": "Movies"}))
        .await
        .assert_redirect();
    let groups: Vec<String> = db::table("groups")
        .filter(col("playlist_id").eq(output))
        .pluck("name")
        .await?;
    assert_eq!(groups, vec!["Movies".to_owned()]);
    let title: Option<String> = db::table("channels")
        .filter(col("network_id").eq(id))
        .value("title")
        .await?;
    assert_eq!(title.as_deref(), Some("Classics TV"));

    // Disabling a broadcasting network stops it
    db::table("networks")
        .filter(col("id").eq(id))
        .update(
            Values::new()
                .set("broadcast_started_at", "2026-01-01 00:00:00")
                .set("broadcast_pid", 42),
        )
        .await?;
    app.put(format!("/networks/{id}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<ControlNetworkBroadcast>(|job| job.network_id == id && job.action == "stop");
    let enabled: Option<bool> = db::table("channels")
        .filter(col("network_id").eq(id))
        .value("enabled")
        .await?;
    assert_eq!(enabled, Some(false));

    app.post(format!("/networks/{id}/generate"))
        .acting_as(&alice)
        .json(json!({"mode": "reset"}))
        .await
        .assert_redirect();
    queue.assert_pushed_where::<GenerateNetworkSchedule>(|job| job.options.network_id == id && job.options.force_reset);

    // Start needs a schedule first
    db::table("networks")
        .filter(col("id").eq(id))
        .update(
            Values::new()
                .set("broadcast_started_at", None::<String>)
                .set("broadcast_pid", None::<i32>)
                .set("broadcast_enabled", true),
        )
        .await?;
    app.post(format!("/networks/{id}/start"))
        .acting_as(&alice)
        .await
        .assert_status(422);

    app.post("/networks/logo")
        .acting_as(&alice)
        .json(json!({"keys": [id.to_string()], "logo": "https://example.com/logo.png"}))
        .await
        .assert_redirect();
    let logo: Option<String> = db::table("networks").filter(col("id").eq(id)).value("logo").await?;
    assert_eq!(logo.as_deref(), Some("https://example.com/logo.png"));

    app.delete(format!("/networks/{id}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/networks");
    assert_eq!(db::table("networks").filter(col("id").eq(id)).count().await?, 0);
    assert_eq!(
        db::table("channels")
            .filter(col("playlist_id").eq(output))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("groups")
            .filter(col("playlist_id").eq(output))
            .count()
            .await?,
        0
    );
    queue.assert_pushed_where::<ControlNetworkBroadcast>(|job| job.network_id == id && job.action == "stop_deleted");
    Ok(())
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

#[laravel::test]
async fn a_networks_content_is_added_edited_chained_and_removed(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let source = insert(
        "playlists",
        Values::new()
            .set("name", "Jellyfin")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id),
    )
    .await?;
    let server = insert(
        "media_server_integrations",
        Values::new()
            .set("name", "Jellyfin")
            .set("type", "jellyfin")
            .set("user_id", alice.id)
            .set("playlist_id", source),
    )
    .await?;
    let movie = |title: &'static str, duration: &'static str| {
        Values::new()
            .set("name", title)
            .set("title", title)
            .set("playlist_id", source)
            .set("user_id", alice.id)
            .set("is_vod", true)
            .set("enabled", true)
            .set("info", json!({"duration": duration}))
    };
    let heat = insert("channels", movie("Heat", "02:50:00")).await?;
    let alien = insert("channels", movie("Alien", "")).await?;
    let series = insert(
        "series",
        Values::new()
            .set("name", "Lost")
            .set("import_batch_no", "x")
            .set("user_id", alice.id)
            .set("playlist_id", source),
    )
    .await?;
    let season = insert(
        "seasons",
        Values::new()
            .set("name", "Season 1")
            .set("import_batch_no", "x")
            .set("user_id", alice.id)
            .set("playlist_id", source)
            .set("series_id", series),
    )
    .await?;
    let pilot = insert(
        "episodes",
        Values::new()
            .set("title", "Pilot")
            .set("import_batch_no", "x")
            .set("user_id", alice.id)
            .set("playlist_id", source)
            .set("series_id", series)
            .set("season_id", season)
            .set("season", 1)
            .set("episode_num", 1)
            .set("enabled", true)
            .set("info", json!({"duration_secs": 2700})),
    )
    .await?;
    let network = insert(
        "networks",
        Values::new()
            .set("name", "Classics")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id)
            .set("media_server_integration_id", server),
    )
    .await?;

    app.post(format!("/networks/{network}/content/pick/movies"))
        .acting_as(&alice)
        .json(json!({"search": "hea"}))
        .await
        .assert_ok()
        .assert_json_path("total", 1)
        .assert_json_path("rows.0.cells.title", "Heat");
    app.post(format!("/networks/{network}/content/movies"))
        .acting_as(&alice)
        .json(json!({"movies": [heat.to_string(), alien.to_string()]}))
        .await
        .assert_redirect();
    app.post(format!("/networks/{network}/content/episodes"))
        .acting_as(&alice)
        .json(json!({"episodes": [pilot.to_string()]}))
        .await
        .assert_redirect();
    // A content change regenerates a sequential schedule, once
    queue.assert_pushed_times::<GenerateNetworkSchedule>(1);

    app.get(format!("/networks/{network}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.rows.0.cells.title", "Heat")
        .equals("table.rows.0.cells.duration", "2h 50m")
        .equals("table.rows.1.cells.duration", "~30m (default)")
        .equals("table.rows.2.cells.type", "Episode")
        .equals("table.rows.2.cells.title", "Lost S1E1 - Pilot")
        .equals("table.rows.2.cells.duration", "45m");

    let ids: Vec<i64> = db::table("network_content")
        .filter(col("network_id").eq(network))
        .order_by(col("sort_order").asc())
        .pluck("id")
        .await?;
    assert_eq!(ids.len(), 3);

    // A pin needs a day and a time
    app.put(format!("/networks/{network}/content/{}", ids[2]))
        .acting_as(&alice)
        .json(json!({"sort_order": 3, "weight": 1, "pin_day_of_week": "monday"}))
        .await
        .assert_invalid(&["pin_time_of_day"]);
    app.put(format!("/networks/{network}/content/{}", ids[2]))
        .acting_as(&alice)
        .json(json!({"sort_order": 3, "weight": 2, "pin_day_of_week": "monday", "pin_time_of_day": "20:00"}))
        .await
        .assert_redirect();

    // Pinned items can't be chained; the others can
    app.post(format!("/networks/{network}/content/chain"))
        .acting_as(&alice)
        .json(json!({"keys": [ids[1].to_string(), ids[2].to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("network_content")
            .filter(col("network_id").eq(network) & col("chain_id").is_not_null())
            .count()
            .await?,
        0
    );
    app.post(format!("/networks/{network}/content/chain"))
        .acting_as(&alice)
        .json(json!({"keys": [ids[1].to_string(), ids[0].to_string()]}))
        .await
        .assert_redirect();
    let chains: Vec<Option<i64>> = db::table("network_content")
        .filter(col("id").is_in(vec![ids[0], ids[1]]))
        .pluck("chain_id")
        .await?;
    assert_eq!(chains, vec![Some(ids[0]), Some(ids[0])]);

    // Removing one of two chained items undoes the chain
    app.delete(format!("/networks/{network}/content/{}", ids[1]))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(
        db::table("network_content")
            .filter(col("network_id").eq(network) & col("chain_id").is_not_null())
            .count()
            .await?,
        0
    );

    // The last item gone clears the schedule
    insert(
        "network_programmes",
        Values::new()
            .set("network_id", network)
            .set("title", "Heat")
            .set("start_time", "2026-01-01 00:00:00")
            .set("end_time", "2026-01-01 02:50:00")
            .set("duration_seconds", 10200)
            .set("contentable_type", "App\\Models\\Channel")
            .set("contentable_id", heat),
    )
    .await?;
    app.delete(format!("/networks/{network}/content"))
        .acting_as(&alice)
        .json(json!({"keys": [ids[0].to_string(), ids[2].to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("network_programmes")
            .filter(col("network_id").eq(network))
            .count()
            .await?,
        0
    );
    Ok(())
}

/// The Output Playlist select's Create (`createOptionUsing()`): a network output playlist of the
/// user's own, as the select's new option.
#[laravel::test]
async fn an_output_playlist_is_created_from_the_select(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let carol = user("carol@example.com", json!([])).await?;

    app.post("/networks/output-playlists")
        .acting_as(&carol)
        .json(json!({"name": "Not Mine"}))
        .await
        .assert_forbidden();
    app.post("/networks/output-playlists")
        .acting_as(&alice)
        .json(json!({"name": ""}))
        .await
        .assert_status(422);

    let response = app
        .post("/networks/output-playlists")
        .acting_as(&alice)
        .json(json!({"name": "My Networks"}))
        .await;
    response.assert_ok();
    let playlist: i64 = db::table("playlists")
        .filter(col("user_id").eq(alice.id) & col("name").eq("My Networks"))
        .value("id")
        .await?
        .or_abort(404)?;
    response
        .assert_json_path("option.value", playlist.to_string())
        .assert_json_path("option.label", "My Networks")
        .assert_json_path("title", "Output playlist created");
    app.assert_database_has(
        "playlists",
        json!({"id": playlist, "is_network_playlist": true, "id_channel_by": "stream_id"}),
    )
    .await;

    Ok(())
}

#[laravel::test]
async fn the_create_wizard_checks_a_step_before_moving_on(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", json!(["use_integrations"])).await?;
    let server = media_server(&alice).await?;
    let step = |only: &str, body: serde_json::Value| {
        app.post("/networks")
            .acting_as(&alice)
            .header("Precognition", "true")
            .header("Precognition-Validate-Only", only)
            .json(body)
    };

    // The Media Server step: one is picked (the select offers only the user's own, which the
    // save checks), and only the step's fields answer
    step(
        "media_server_integration_id",
        json!({"media_server_integration_id": ""}),
    )
    .await
    .assert_invalid(&["media_server_integration_id"])
    .assert_valid(&["name"]);
    step(
        "media_server_integration_id",
        json!({"media_server_integration_id": server.to_string()}),
    )
    .await
    .assert_successful_precognition();
    // The Network Info step: a name
    step("name,channel_number", json!({"name": "", "channel_number": 0}))
        .await
        .assert_invalid(&["name", "channel_number"]);
    step(
        "name,channel_number",
        json!({"name": "Classics", "channel_number": 100}),
    )
    .await
    .assert_successful_precognition();

    // Nothing is saved
    assert!(
        !db::table("networks")
            .filter(col("user_id").eq(alice.id))
            .exists()
            .await?
    );
    Ok(())
}
