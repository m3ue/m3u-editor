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
