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
