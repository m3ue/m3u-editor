//! The in-app player: the stream a Play action opens (only the user's own), the progress kept
//! while watching, stopping a closed player's proxy stream, and the player in a tab of its own.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::http::client;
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
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn playlist(owner: &User) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn channel(owner: &User, playlist: i64, title: &str, is_vod: bool) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("title", title)
                .set("name", title)
                .set("url", format!("http://provider.test/{title}"))
                .set("is_vod", is_vod)
                .set("user_id", owner.id)
                .set("playlist_id", playlist),
            "id",
        )
        .await
}

#[laravel::test]
async fn a_play_action_opens_only_the_users_own_streams(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let playlist = playlist(&alice).await?;
    let news = channel(&alice, playlist, "News", false).await?;

    app.get(format!("/player/items/channel/{news}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("title", "News")
        .assert_json_path("type", "channel")
        .assert_json_path("content_type", "live")
        .assert_json_path_where("url", |url: String| {
            url.contains("/live/") && url.ends_with("?proxy=true&player=true")
        });

    // A display name with a space is percent-encoded in the path, as the stream route decodes it
    db::table("users")
        .filter(col("id").eq(alice.id))
        .update(Values::new().set("name", "Owner QA"))
        .await?;
    app.get(format!("/player/items/channel/{news}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path_where("url", |url: String| url.starts_with("/live/Owner%20QA/"));

    app.get(format!("/player/items/channel/{news}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/player/items/unknown/{news}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn watch_history_and_progress_rows_play_what_they_were_for(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let playlist = playlist(&alice).await?;
    let movie = channel(&alice, playlist, "Movie", true).await?;

    // Saving progress makes the admin viewer, and fetching reads it back
    app.post("/player/progress")
        .acting_as(&alice)
        .json(json!({"content_type": "vod", "stream_id": movie, "position_seconds": 120, "duration_seconds": 600}))
        .await
        .assert_ok();
    app.get(format!("/player/progress?content_type=vod&stream_id={movie}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("position_seconds", 120)
        .assert_json_path("duration_seconds", 600);
    app.post("/player/progress")
        .acting_as(&alice)
        .json(json!({"content_type": "vod"}))
        .await
        .assert_status(400);

    let entry: i64 = db::table("viewer_watch_progress")
        .filter(col("stream_id").eq(movie))
        .value("id")
        .await?
        .or_abort(404)?;
    app.get(format!("/player/items/watch-progress/{entry}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("title", "Movie")
        .assert_json_path("content_type", "vod");

    let session: i64 = db::table("stream_watch_sessions")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("content_type", "vod")
                .set("channel_id", movie)
                .set("proxy_stream_id", "stream")
                .set("proxy_client_id", "client")
                .set("started_at", laravel::now()),
            "id",
        )
        .await?;
    app.get(format!("/player/items/watch-session/{session}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("title", "Movie");

    let bob = user("bob@example.com").await?;
    app.get(format!("/player/items/watch-session/{session}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn progress_is_kept_only_on_the_users_own_playlists(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let his = playlist(&bob).await?;
    let playlist = playlist(&alice).await?;
    let movie = channel(&alice, playlist, "Movie", true).await?;

    app.post("/player/progress")
        .acting_as(&alice)
        .json(json!({"content_type": "vod", "stream_id": movie, "position_seconds": 1810, "duration_seconds": 6000}))
        .await
        .assert_ok();

    // GHSA-qw49-wmr6-h59h: another user can neither read nor overwrite it
    app.get(format!("/player/progress?content_type=vod&stream_id={movie}"))
        .acting_as(&bob)
        .await
        .assert_status(401);
    app.post("/player/progress")
        .acting_as(&bob)
        .json(json!({"content_type": "vod", "stream_id": movie, "position_seconds": 5999, "duration_seconds": 6000, "completed": true}))
        .await
        .assert_status(401);

    app.get(format!("/player/progress?content_type=vod&stream_id={movie}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("position_seconds", 1810)
        .assert_json_path("completed", false);

    // Nor put her movie in his own history (GHSA-cm82-9h7p-m778)
    app.post("/player/progress")
        .acting_as(&bob)
        .json(json!({"content_type": "vod", "stream_id": movie, "playlist_id": his, "position_seconds": 60}))
        .await
        .assert_status(404);
    Ok(())
}

#[laravel::test]
async fn closing_a_player_stops_its_stream_and_the_popout_checks_what_it_plays(
    app: Application,
) -> laravel::Result<()> {
    let _http = client::fake().with("*", client::response().body(json!({"success": true}).to_string()));
    let alice = user("alice@example.com").await?;
    let playlist = playlist(&alice).await?;
    let news = channel(&alice, playlist, "News", false).await?;

    app.post("/player/stop")
        .acting_as(&alice)
        .json(json!({"id": news, "type": "channel", "client_id": "abc-123"}))
        .await
        .assert_no_content();
    app.post("/player/stop")
        .acting_as(&alice)
        .json(json!({"type": "channel"}))
        .await
        .assert_status(422);

    app.get("/player/popout?url=%2Flive%2Fu%2Fp%2F1.ts&format=ts&title=News&content_type=live&client_id=abc-123")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .component("player/Popout")
        .equals("item.title", "News")
        .equals("client_id", "abc-123");
    // An AIOStreams title keeps its watch details, which its progress is saved with
    let details = json!({
        "aio_item_id": "tt1", "aio_integration_id": 4, "title": "Heat", "episode_title": null,
        "season_number": null, "episode_number": null, "thumbnail_url": null, "backdrop_url": null,
        "rating": "8.3", "year": "1995", "plot": null,
    })
    .to_string();
    let query = format!(
        "url=%2Faiostreams-media%2F4%2Flive%2Ftoken%2Fstream&format=mkv&title=Heat&content_type=aiostreams&aiostreams={}",
        app::support::url::urlencode(&details)
    );
    app.get(format!("/player/popout?{query}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("item.content_type", "aiostreams")
        .equals("item.type", "aiostreams")
        .equals("item.aiostreams.aio_item_id", "tt1")
        .equals("item.aiostreams.year", "1995");
    // Anything else drops them
    app.get(format!(
        "/player/popout?url=%2Flive%2Fu%2Fp%2F1.ts&content_type=live&aiostreams={}",
        app::support::url::urlencode(&details)
    ))
    .acting_as(&alice)
    .await
    .assert_inertia()
    .equals("item.aiostreams", serde_json::Value::Null);
    app.get("/player/popout?url=javascript%3Aalert(1)&title=News")
        .acting_as(&alice)
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn a_finished_recording_plays_in_its_files_format(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let playlist = playlist(&alice).await?;
    let setting = db::table("dvr_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("playlist_id", playlist)
                .set("dvr_output_format", "ts"),
            "id",
        )
        .await?;
    let recording = |file_path: Option<&str>| {
        db::table("dvr_recordings").insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", alice.id)
                .set("dvr_setting_id", setting)
                .set("title", "Evening News")
                .set("status", "completed")
                .set("file_path", file_path.map(str::to_owned))
                .set("scheduled_start", laravel::now())
                .set("scheduled_end", laravel::now()),
            "id",
        )
    };

    // Recorded as MP4 before the setting changed to MPEG-TS: still played as the MP4 it is
    let mp4 = recording(Some("News/Evening.MP4")).await?;
    app.get(format!("/player/items/dvr-recording/{mp4}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("format", "mp4");

    // A file of no known extension falls back to the setting's format
    let unnamed = recording(None).await?;
    app.get(format!("/player/items/dvr-recording/{unnamed}"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("format", "ts");
    Ok(())
}
