//! Playlist Viewers: the list scoped to the user's playlists, the deletes that leave admin
//! viewers, Clear Watch Progress, and the watch progress relink and its preview.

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
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn playlist(owner: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn viewer(playlist: i64, name: &str, admin: bool) -> laravel::Result<i64> {
    db::table("playlist_viewers")
        .insert_get_id(
            Values::new()
                .set("ulid", format!("{:0>26}", name.to_uppercase()))
                .set("name", name)
                .set("is_admin", admin)
                .set("viewerable_type", "playlist")
                .set("viewerable_id", playlist),
            "id",
        )
        .await
}

async fn progress(viewer: i64, stream_id: Option<i64>, tmdb_id: Option<i64>) -> laravel::Result<i64> {
    db::table("viewer_watch_progress")
        .insert_get_id(
            Values::new()
                .set("playlist_viewer_id", viewer)
                .set("content_type", "vod")
                .set("stream_id", stream_id)
                .set("tmdb_id", tmdb_id),
            "id",
        )
        .await
}

async fn stream_of(progress: i64) -> laravel::Result<Option<Option<i64>>> {
    db::table("viewer_watch_progress")
        .select(["stream_id"])
        .filter(col("id").eq(progress))
        .first::<(Option<i64>,)>()
        .await
        .map(|row| row.map(|(stream,)| stream))
}

#[laravel::test]
async fn viewers_are_listed_cleared_relinked_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    let theirs = playlist(&bob, "Theirs").await?;
    let admin = viewer(source, "Admin", true).await?;
    let kid = viewer(source, "Kid", false).await?;
    let stranger = viewer(theirs, "Stranger", false).await?;

    // A movie whose row was recreated with a new id, a stale row without a TMDB id, and one
    // added by hand for a title not in the library yet
    let movie: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("title", "Heat")
                .set("is_vod", true)
                .set("tmdb_id", "949"),
            "id",
        )
        .await?;
    let stale = progress(kid, Some(movie + 1000), Some(949)).await?;
    let gone = progress(kid, Some(movie + 2000), None).await?;
    let manual = progress(kid, None, Some(12345)).await?;
    let others = progress(stranger, Some(movie + 3000), None).await?;

    app.get("/playlist-viewers")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlist-viewers/Index")
        .has_count("table.rows", 2)
        .equals("table.rows.1.cells.name", "Kid")
        .equals("table.rows.1.cells.viewerable_type", "Playlist")
        .equals("table.rows.1.cells.playlist", "Provider")
        .equals("table.rows.1.cells.watch_progress_count", 3);

    // The preview changes nothing; the relink fixes the stale row, drops the gone one, keeps
    // the manual one, and leaves Bob's viewers alone
    app.post("/playlist-viewers/relink/preview")
        .acting_as(&alice)
        .json(json!({"playlist_scope": null}))
        .await
        .assert_redirect();
    assert_eq!(stream_of(stale).await?, Some(Some(movie + 1000)));
    app.post("/playlist-viewers/relink")
        .acting_as(&alice)
        .json(json!({"playlist_scope": format!("playlist|{source}")}))
        .await
        .assert_redirect();
    assert_eq!(stream_of(stale).await?, Some(Some(movie)));
    assert_eq!(stream_of(gone).await?, None);
    assert_eq!(stream_of(manual).await?, Some(None));
    assert_eq!(stream_of(others).await?, Some(Some(movie + 3000)));
    app.post("/playlist-viewers/relink")
        .acting_as(&alice)
        .json(json!({"playlist_scope": format!("playlist|{theirs}")}))
        .await
        .assert_not_found();

    app.post(format!("/playlist-viewers/{stranger}/clear-progress"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.post("/playlist-viewers/clear-progress")
        .acting_as(&alice)
        .json(json!({"keys": [kid.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(stream_of(stale).await?, None);

    // Admin viewers stay
    app.delete(format!("/playlist-viewers/{admin}"))
        .acting_as(&alice)
        .await
        .assert_forbidden();
    app.delete("/playlist-viewers")
        .acting_as(&alice)
        .json(json!({"keys": [admin.to_string(), kid.to_string()]}))
        .await
        .assert_redirect();
    assert!(db::table("playlist_viewers").filter(col("id").eq(kid)).exists().await?);
    app.delete(format!("/playlist-viewers/{kid}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert!(!db::table("playlist_viewers").filter(col("id").eq(kid)).exists().await?);
    assert!(
        db::table("playlist_viewers")
            .filter(col("id").eq(admin))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn a_viewers_watch_progress_is_listed_edited_and_marked(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let eve = user("eve@example.com").await?;
    let playlist = playlist(&bob, "Provider").await?;
    let viewer = viewer(playlist, "Kids", false).await?;
    let movie: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "Movie")
                .set("title", "The Movie")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("is_vod", true)
                .set("year", "1999"),
            "id",
        )
        .await?;
    let watched = progress(viewer, Some(movie), None).await?;
    let unlinked = progress(viewer, None, Some(603)).await?;
    db::table("viewer_watch_progress")
        .filter(col("id").eq(watched))
        .update(
            Values::new()
                .set("position_seconds", 600)
                .set("duration_seconds", 1200)
                .set("watch_count", 2),
        )
        .await?;
    db::table("viewer_watch_progress")
        .filter(col("id").eq(unlinked))
        .update(Values::new().set("title", "Lost Film"))
        .await?;

    app.get(format!("/playlist-viewers/{viewer}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    let response = app
        .get(format!("/playlist-viewers/{viewer}?activeTab=vod"))
        .acting_as(&bob)
        .await;
    let page = response.assert_ok().assert_inertia();
    page.component("playlist-viewers/Show").equals("title", "Kids");
    let rows = page.page().props["table"]["rows"].clone();
    let row = |id: i64| {
        rows.as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["key"].as_str().and_then(|key| key.parse::<i64>().ok()) == Some(id))
            })
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(row(watched)["cells"]["title"], "The Movie");
    assert_eq!(row(watched)["descriptions"]["title"], "Movie · 1999");
    assert_eq!(row(watched)["cells"]["progress"], 50);
    assert_eq!(row(watched)["cells"]["completed"], "10:00 / 20:00 (50%)");
    assert_eq!(row(watched)["cells"]["watch_count"], "2 plays");
    assert_eq!(row(unlinked)["cells"]["title"], "Lost Film");
    assert_eq!(row(unlinked)["cells"]["link_status"], "Not in playlist");

    // An entry can name any id: another user's movie shows and searches as no title at all
    let hidden: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "Secret")
                .set("title", "Eve's Secret")
                .set("user_id", eve.id)
                .set("is_vod", true),
            "id",
        )
        .await?;
    let stray = progress(viewer, Some(hidden), None).await?;
    let rows_of = async |search: &str| {
        let response = app
            .get(format!("/playlist-viewers/{viewer}?activeTab=vod&search={search}"))
            .acting_as(&bob)
            .await;
        response.assert_ok().assert_dont_see("Eve's Secret");
        response.assert_inertia().page().props["table"]["rows"].clone()
    };
    assert_eq!(rows_of("").await.as_array().map(Vec::len), Some(3));
    assert_eq!(rows_of("Secret").await, json!([]));
    let found = rows_of("Movie").await;
    assert_eq!(found.as_array().map(Vec::len), Some(1));
    assert_eq!(found[0]["key"], json!(watched.to_string()));
    db::table("viewer_watch_progress")
        .filter(col("id").eq(stray))
        .delete()
        .await?;

    // Edit: the position clamped to the duration
    app.put(format!("/watch-progress/{watched}"))
        .acting_as(&bob)
        .json(json!({"position": "1:30:00", "duration": "45:00", "completed": false}))
        .await
        .assert_redirect();
    let (position, duration): (i32, Option<i32>) = db::table("viewer_watch_progress")
        .select(["position_seconds", "duration_seconds"])
        .filter(col("id").eq(watched))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((position, duration), (2700, Some(2700)));
    app.put(format!("/watch-progress/{watched}"))
        .acting_as(&bob)
        .json(json!({"position": "1:75"}))
        .await
        .assert_invalid(&["position"]);

    // Unwatched restarts; watched completes at the duration
    app.post("/watch-progress/mark-unwatched")
        .acting_as(&bob)
        .json(json!({"keys": [watched.to_string()]}))
        .await
        .assert_redirect();
    app.post("/watch-progress/mark-watched")
        .acting_as(&bob)
        .json(json!({"keys": [watched.to_string(), unlinked.to_string()]}))
        .await
        .assert_redirect();
    let (position, completed): (i32, bool) = db::table("viewer_watch_progress")
        .select(["position_seconds", "completed"])
        .filter(col("id").eq(watched))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((position, completed), (2700, true));

    // Someone else can't delete it
    app.delete(format!("/watch-progress/{unlinked}"))
        .acting_as(&eve)
        .await
        .assert_not_found();
    app.delete(format!("/watch-progress/{unlinked}"))
        .acting_as(&bob)
        .await
        .assert_redirect();
    assert_eq!(stream_of(unlinked).await?, None);
    Ok(())
}

#[laravel::test]
async fn progress_is_added_for_a_title_picked_on_tmdb(app: Application) -> laravel::Result<()> {
    let _http = laravel::http::client::fake()
        .with(
            "*/movie/603*",
            json!({"id": 603, "title": "The Matrix", "release_date": "1999-03-31", "overview": "Neo.", "poster_path": "/matrix.jpg", "vote_average": 8.24, "runtime": 136}),
        )
        .with(
            "*/movie/604*",
            json!({"id": 604, "title": "The Matrix Reloaded", "release_date": "2003-05-15", "runtime": 138}),
        )
        .with(
            "*/tv/1399/season/1*",
            json!({"id": 3624, "season_number": 1, "episodes": [
                {"id": 63056, "episode_number": 1, "name": "Winter Is Coming", "runtime": 62},
                {"id": 63057, "episode_number": 2, "name": "The Kingsroad", "runtime": 56},
            ]}),
        )
        .with("*/tv/1399*", json!({"id": 1399, "name": "Game of Thrones", "first_air_date": "2011-04-17"}))
        .prevent_stray_requests();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist(&alice, "Provider").await?;
    let watcher = viewer(source, "Watcher", false).await?;

    // Without a TMDB key, Add Progress says why it can't search
    app.get(format!("/playlist-viewers/{watcher}?activeTab=vod"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("add_progress.media_type", "movie")
        .equals(
            "add_progress.unavailable",
            "Add a TMDB API key in Settings to search titles.",
        );
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.get(format!("/playlist-viewers/{watcher}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("add_progress", serde_json::Value::Null);
    app.get(format!("/playlist-viewers/{watcher}?activeTab=episode"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("add_progress.media_type", "tv")
        .equals("add_progress.unavailable", serde_json::Value::Null);

    // The library's movie is linked, with the library's runtime
    let movie: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "The Matrix")
                .set("title", "The Matrix")
                .set("playlist_id", source)
                .set("user_id", alice.id)
                .set("is_vod", true)
                .set("enabled", true)
                .set("tmdb_id", "603")
                .set("info", json!({"duration_secs": 8160})),
            "id",
        )
        .await?;
    app.get(format!(
        "/playlist-viewers/{watcher}/progress/duration?media_type=movie&tmdb_id=603"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_path("duration", "2:16:00");
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&alice)
        .json(json!({"media_type": "movie", "position": "0:00"}))
        .await
        .assert_unprocessable();
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&bob)
        .json(json!({"media_type": "movie", "tmdb_id": 603, "position": "10:00"}))
        .await
        .assert_not_found();
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&alice)
        .json(json!({"media_type": "movie", "tmdb_id": 603, "position": "3:00:00"}))
        .await
        .assert_redirect();
    let linked = || {
        db::table("viewer_watch_progress").filter(col("playlist_viewer_id").eq(watcher) & col("stream_id").eq(movie))
    };
    assert_eq!(linked().count().await?, 1);
    // Clamped to the library's duration, which it stores
    assert_eq!(linked().value::<i32>("position_seconds").await?, Some(8160));
    assert_eq!(linked().value::<i32>("duration_seconds").await?, Some(8160));

    // A movie the library lacks is unlinked, with TMDB's details
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&alice)
        .json(json!({"media_type": "movie", "tmdb_id": 604, "position": "5", "completed": true}))
        .await
        .assert_redirect();
    let unlinked = || {
        db::table("viewer_watch_progress")
            .filter(col("playlist_viewer_id").eq(watcher) & col("stream_id").is_null() & col("tmdb_id").eq(604))
    };
    assert_eq!(
        unlinked().value::<String>("title").await?.as_deref(),
        Some("The Matrix Reloaded")
    );
    assert_eq!(unlinked().value::<String>("year").await?.as_deref(), Some("2003"));
    assert_eq!(unlinked().value::<i32>("position_seconds").await?, Some(300));
    assert_eq!(unlinked().value::<i32>("duration_seconds").await?, Some(8280));

    // A series' episodes, and an episode recorded by season and number
    app.get(format!(
        "/playlist-viewers/{watcher}/progress/episodes?tmdb_id=1399&season=1"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_path("0.value", "1")
    .assert_json_path("1.label", "E2 - The Kingsroad");
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&alice)
        .json(json!({"media_type": "tv", "tmdb_id": 1399, "season_number": 1, "position": "1:00"}))
        .await
        .assert_unprocessable();
    app.post(format!("/playlist-viewers/{watcher}/progress"))
        .acting_as(&alice)
        .json(json!({"media_type": "tv", "tmdb_id": 1399, "season_number": 1, "episode_number": 2, "position": "1:00"}))
        .await
        .assert_redirect();
    let episode = || {
        db::table("viewer_watch_progress")
            .filter(col("playlist_viewer_id").eq(watcher) & col("content_type").eq("episode"))
    };
    assert_eq!(episode().value::<i64>("tmdb_id").await?, Some(63057));
    assert_eq!(
        episode().value::<String>("episode_title").await?.as_deref(),
        Some("The Kingsroad")
    );
    assert_eq!(
        episode().value::<String>("title").await?.as_deref(),
        Some("Game of Thrones")
    );
    assert_eq!(episode().value::<i16>("episode_number").await?, Some(2));
    assert_eq!(episode().value::<i32>("duration_seconds").await?, Some(3360));
    Ok(())
}

/// A recording's row takes its poster from what the library filed it as: its series' cover,
/// else the movie's logo, else the programme data's icon (an accessor, not a column of the
/// recordings).
#[laravel::test]
async fn a_viewers_recording_progress_shows_its_poster(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let playlist = playlist(&bob, "Provider").await?;
    let viewer = viewer(playlist, "Kids", false).await?;
    let setting: i64 = db::table("dvr_settings")
        .insert_get_id(Values::new().set("playlist_id", playlist).set("user_id", bob.id), "id")
        .await?;
    let recording = |title: &'static str| {
        db::table("dvr_recordings").insert_get_id(
            Values::new()
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", bob.id)
                .set("dvr_setting_id", setting)
                .set("status", "completed")
                .set("title", title)
                .set("scheduled_start", laravel::now())
                .set("scheduled_end", laravel::now())
                .set(
                    "epg_programme_data",
                    json!({"icon": format!("http://guide.test/{title}.jpg")}),
                ),
            "id",
        )
    };
    let guide_only: i64 = recording("news").await?;
    let filed_episode: i64 = recording("nature").await?;
    let filed_movie: i64 = recording("film").await?;

    // Filed as an episode of a series with a cover, and as a movie with a logo
    let series: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Nature Hour")
                .set("cover", "http://library.test/nature-cover.jpg")
                .set("import_batch_no", "batch")
                .set("user_id", bob.id)
                .set("playlist_id", playlist),
            "id",
        )
        .await?;
    let season: i64 = db::table("seasons")
        .insert_get_id(
            Values::new()
                .set("name", "Season 1")
                .set("import_batch_no", "batch")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("series_id", series),
            "id",
        )
        .await?;
    db::table("episodes")
        .insert_get_id(
            Values::new()
                .set("title", "Pilot")
                .set("import_batch_no", "batch")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("series_id", series)
                .set("season_id", season)
                .set("dvr_recording_id", filed_episode),
            "id",
        )
        .await?;
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "Film")
                .set("logo", "http://library.test/film-poster.jpg")
                .set("user_id", bob.id)
                .set("playlist_id", playlist)
                .set("is_vod", true)
                .set("dvr_recording_id", filed_movie),
            "id",
        )
        .await?;

    let mut progress = Vec::new();
    for recording in [guide_only, filed_episode, filed_movie] {
        let id: i64 = db::table("viewer_watch_progress")
            .insert_get_id(
                Values::new()
                    .set("playlist_viewer_id", viewer)
                    .set("content_type", "dvr_recording")
                    .set("stream_id", recording),
                "id",
            )
            .await?;
        progress.push(id);
    }

    let response = app
        .get(format!("/playlist-viewers/{viewer}?activeTab=dvr_recording"))
        .acting_as(&bob)
        .await;
    let page = response.assert_ok().assert_inertia();
    let rows = page.page().props["table"]["rows"].clone();
    let poster = |id: i64| {
        rows.as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["key"].as_str() == Some(id.to_string().as_str()))
            })
            .map(|row| row["cells"]["poster"].clone())
            .unwrap_or_default()
    };
    assert_eq!(poster(progress[0]), "http://guide.test/news.jpg");
    assert_eq!(poster(progress[1]), "http://library.test/nature-cover.jpg");
    assert_eq!(poster(progress[2]), "http://library.test/film-poster.jpg");
    Ok(())
}
