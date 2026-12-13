//! The playlist viewer (the old guest panel at `/playlist/v/{uuid}`): signing in with the
//! playlist's Xtream login, the navigation it reaches, and the guide it makes playable.

use laravel::db::{self, Values};
use laravel::testing::prelude::*;

struct Fixture {
    uuid: String,
    film: i64,
    elsewhere: i64,
    show: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Owner")
                .set("email", "owner@example.com")
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Family")
                .set("uuid", uuid.clone())
                .set("user_id", user_id)
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    let other_playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Other")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id)
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    let mut channels = Vec::new();
    for (title, is_vod, enabled, playlist) in [
        ("News", false, true, playlist_id),
        ("Sports", false, true, playlist_id),
        ("Off", false, false, playlist_id),
        ("Film", true, true, playlist_id),
        ("Hidden Film", true, false, playlist_id),
        ("Elsewhere", true, true, other_playlist_id),
    ] {
        let id: i64 = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("title", title)
                    .set("name", title)
                    .set("url", "https://example.com/stream")
                    .set("group", "Movies")
                    .set("is_vod", is_vod)
                    .set("enabled", enabled)
                    .set("playlist_id", playlist)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        channels.push(id);
    }
    let category_id: i64 = db::table("categories")
        .insert_get_id(
            Values::new()
                .set("name", "Drama")
                .set("name_internal", "Drama")
                .set("playlist_id", playlist_id)
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let mut series = Vec::new();
    for (name, enabled) in [("Show", true), ("Cancelled", false)] {
        let id: i64 = db::table("series")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("plot", "A family drama.")
                    .set("import_batch_no", "batch")
                    .set("youtube_trailer", "abc123")
                    .set("enabled", enabled)
                    .set("category_id", category_id)
                    .set("playlist_id", playlist_id)
                    .set("user_id", user_id),
                "id",
            )
            .await?;
        series.push(id);
    }
    let auth_id: i64 = db::table("playlist_auths")
        .insert_get_id(
            Values::new()
                .set("name", "Den")
                .set("username", "viewer")
                .set("password", "secret")
                .set("enabled", true)
                .set("user_id", user_id),
            "id",
        )
        .await?;
    db::table("authenticatables")
        .insert(
            Values::new()
                .set("playlist_auth_id", auth_id)
                .set("authenticatable_type", "playlist")
                .set("authenticatable_id", playlist_id),
        )
        .await?;
    Ok(Fixture {
        uuid,
        film: channels[3],
        elsewhere: channels[5],
        show: series[0],
    })
}

#[laravel::test]
async fn viewers_sign_in_with_the_playlist_login(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let live = format!("/playlist/v/{}/live", fixture.uuid);

    app.get(format!("/playlist/v/{}", fixture.uuid))
        .await
        .assert_redirect_to(&live);
    app.get("/playlist/v/00000000-0000-4000-9000-00000000dead/live")
        .await
        .assert_not_found();

    // Signed out: the sign-in form, and only Live TV in the navigation
    app.get(&live)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/Live")
        .equals("shell.signed_in", false)
        .equals("shell.name", "Family")
        .equals("viewer", serde_json::Value::Null)
        .has_count("shell.nav", 1);

    let login = format!("/playlist/v/{}/login", fixture.uuid);
    app.post(&login)
        .from(&live)
        .form([("username", "viewer"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["username"]);
    let signed_in = app
        .post(&login)
        .form([("username", "viewer"), ("password", "secret")])
        .await;
    signed_in.assert_redirect_to(&live);

    // Signed in: the guide, and the pages with their counts
    app.get(&live)
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("shell.signed_in", true)
        .equals("username", "viewer")
        .equals("viewer.api_url", format!("/api/epg/playlist/{}/data", fixture.uuid))
        .equals("shell.nav.0.badge", "2")
        .equals("shell.nav.1.key", "vod")
        .equals("shell.nav.1.badge", "1")
        .equals("shell.nav.2.key", "series")
        .has_count("shell.nav", 3);

    // Signing out forgets the login
    let signed_out = app
        .post(format!("/playlist/v/{}/logout", fixture.uuid))
        .with_cookies_from(&signed_in)
        .await;
    signed_out.assert_redirect_to(&live);
    app.get(&live)
        .with_cookies_from(&signed_out)
        .await
        .assert_inertia()
        .equals("shell.signed_in", false);
    Ok(())
}

#[laravel::test]
async fn signed_in_viewers_browse_the_playlists_vod_and_series(app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let base = format!("/playlist/v/{}", fixture.uuid);

    // Signed out, the pages send the guest to sign in
    app.get(format!("{base}/vod"))
        .await
        .assert_redirect_to(format!("{base}/live"));

    let signed_in = app
        .post(format!("{base}/login"))
        .form([("username", "viewer"), ("password", "secret")])
        .await;

    // The playlist's enabled movies only
    app.get(format!("{base}/vod"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/List")
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.info", "Film")
        .equals("table.rows.0.cells.group", "Movies");
    app.get(format!("{base}/vod/{}", fixture.film))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .component("guest/Show")
        .equals("media.name", "Film")
        .equals("back.href", format!("{base}/vod"));
    app.get(format!("{base}/vod/{}", fixture.elsewhere))
        .with_cookies_from(&signed_in)
        .await
        .assert_not_found();

    // The playlist's enabled series, with the category, plot and trailer link
    app.get(format!("{base}/series"))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.name", "Show")
        .equals("table.rows.0.cells.category", "Drama")
        .equals("table.rows.0.descriptions.name", "A family drama.")
        .equals(
            "table.rows.0.urls.youtube_trailer",
            "https://www.youtube.com/watch?v=abc123",
        );
    app.get(format!("{base}/series/{}", fixture.show))
        .with_cookies_from(&signed_in)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("media.name", "Show")
        .has_count("seasons", 0);
    Ok(())
}
