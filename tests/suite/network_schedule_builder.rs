//! A manual network's Schedule Builder: adding, inserting, reordering, pinning, removing,
//! copying and clearing a day's programmes, the media pool and the now-playing status.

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
                .set("permissions", json!(["use_integrations"]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn day_count(network: i64, from: &str, to: &str) -> laravel::Result<u64> {
    db::table("network_programmes")
        .filter(
            col("network_id").eq(network)
                & col("start_time").ge(from.parse::<laravel::time::civil::DateTime>()?)
                & col("start_time").lt(to.parse::<laravel::time::civil::DateTime>()?),
        )
        .count()
        .await
}

#[laravel::test]
async fn a_manual_network_schedule_is_built(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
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
    let movie = |title: &'static str, duration: &'static str, owner: i64| {
        Values::new()
            .set("name", title)
            .set("title", title)
            .set("playlist_id", source)
            .set("user_id", owner)
            .set("is_vod", true)
            .set("enabled", true)
            .set("info", json!({"duration": duration}))
            .set("movie_data", json!({"info": {"plot": format!("{title} plot")}}))
    };
    let heat = insert("channels", movie("Heat", "02:50:00", alice.id)).await?;
    let alien = insert("channels", movie("Alien", "", alice.id)).await?;
    let stranger = insert("channels", movie("Stranger", "", bob.id)).await?;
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
            .set("info", json!({"duration_secs": 2700, "plot": "Crash"})),
    )
    .await?;
    let network = insert(
        "networks",
        Values::new()
            .set("name", "Classics")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id)
            .set("schedule_type", "manual")
            .set("schedule_gap_seconds", 60)
            .set("media_server_integration_id", server),
    )
    .await?;
    let base = format!("/networks/{network}/schedule-builder");
    let channel = "App\\Models\\Channel";
    let episode = "App\\Models\\Episode";

    let page = app
        .get(base.clone())
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia();
    page.component("networks/ScheduleBuilder")
        .equals("network.schedule_type", "manual")
        .equals("network.gap_seconds", 60);
    app.get(base.clone()).acting_as(&bob).await.assert_not_found();

    // Added at the end, each after the previous one plus the gap
    app.post(format!("{base}/programmes"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "contentable_type": channel, "contentable_id": heat}))
        .await
        .assert_ok()
        .assert_json_path("success", true)
        .assert_json_path("programmes.0.title", "Heat")
        .assert_json_path("programmes.0.start_hour", 0)
        .assert_json_path("programmes.0.description", "Heat plot");
    let response = app
        .post(format!("{base}/programmes"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "contentable_type": episode, "contentable_id": pilot}))
        .await;
    let body: serde_json::Value = response.assert_ok().json();
    assert_eq!(body["programmes"][1]["title"], "Lost S1E1");
    assert_eq!(body["programmes"][1]["start_hour"], 2);
    assert_eq!(body["programmes"][1]["start_minute"], 51);
    let heat_programme = body["programmes"][0]["id"].as_i64().unwrap();
    let pilot_programme = body["programmes"][1]["id"].as_i64().unwrap();

    // Inserted after the first, pushing the rest down (an unknown length is 30 minutes)
    let response = app
        .post(format!("{base}/programmes"))
        .acting_as(&alice)
        .json(json!({
            "date": "2030-01-07", "timezone": "UTC", "contentable_type": channel,
            "contentable_id": alien, "after": heat_programme,
        }))
        .await;
    let body: serde_json::Value = response.assert_ok().json();
    assert_eq!(body["programmes"][1]["title"], "Alien");
    assert_eq!(body["programmes"][1]["duration_seconds"], 1800);
    assert_eq!(body["programmes"][2]["start_hour"], 3);
    assert_eq!(body["programmes"][2]["start_minute"], 22);
    let alien_programme = body["programmes"][1]["id"].as_i64().unwrap();
    assert_eq!(
        db::table("network_content")
            .filter(col("network_id").eq(network))
            .count()
            .await?,
        3
    );

    // Another user's movie isn't scheduled
    app.post(format!("{base}/programmes"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "contentable_type": channel, "contentable_id": stranger}))
        .await
        .assert_ok()
        .assert_json_path("success", false)
        .assert_json_path("toast.message", "Content not found");

    app.post(format!("{base}/reorder"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "order": [pilot_programme, heat_programme, alien_programme]}))
        .await
        .assert_ok()
        .assert_json_path("programmes.0.title", "Lost S1E1")
        .assert_json_path("programmes.1.start_minute", 46);

    // Pinned at a time of the browser's day
    app.put(format!("{base}/programmes/{alien_programme}/pin"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "time": "20:00"}))
        .await
        .assert_ok()
        .assert_json_path("programmes.2.is_pinned", true)
        .assert_json_path("programmes.2.pinned_start_time", "20:00")
        .assert_json_path("programmes.2.start_hour", 20);

    app.get(format!("{base}/media"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count_at("items", 3)
        .assert_json_path("items.0.title", "Heat")
        .assert_json_path("items.0.duration_display", "2h 50m");
    app.get(format!("{base}/media?all=true&search=hea"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count_at("items", 1)
        .assert_json_path("items.0.title", "Heat");

    app.post(format!("{base}/copy"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-07", "timezone": "UTC", "target": "2030-01-08"}))
        .await
        .assert_ok()
        .assert_json_path("toast.message", "Copied 3 programme(s) to 2030-01-08")
        .assert_json_path("programmes.2.pinned_start_time", "20:00");
    assert_eq!(
        day_count(network, "2030-01-08T00:00:00", "2030-01-09T00:00:00").await?,
        3
    );

    app.delete(format!(
        "{base}/programmes/{pilot_programme}?date=2030-01-07&timezone=UTC"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_path("toast.message", "Programme removed")
    .assert_json_count_at("programmes", 2)
    .assert_json_path("programmes.0.start_hour", 0);

    app.post(format!("{base}/clear"))
        .acting_as(&alice)
        .json(json!({"date": "2030-01-08", "timezone": "UTC"}))
        .await
        .assert_ok()
        .assert_json_path("toast.message", "Cleared 3 programme(s)");
    assert_eq!(
        day_count(network, "2030-01-08T00:00:00", "2030-01-09T00:00:00").await?,
        0
    );

    app.get(format!("{base}/now-playing"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("status", "gap")
        .assert_json_path("next_title", "Heat");

    app.post(format!("{base}/template"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("toast.message", "Schedule window is already one week");

    // A day in another timezone is bounded by its own midnight
    app.get(format!("{base}/day?date=2030-01-06&timezone=America/Denver"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(1)
        .assert_json_path("0.start_hour", 17);
    Ok(())
}
