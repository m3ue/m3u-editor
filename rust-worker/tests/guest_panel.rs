//! The playlist viewer (the old guest panel at `/playlist/v/{uuid}`): signing in with the
//! playlist's Xtream login, the navigation it reaches, and the guide it makes playable.

use laravel::db::{self, Values};
use laravel::testing::prelude::*;

struct Fixture {
    uuid: String,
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
    for (title, is_vod, enabled) in [
        ("News", false, true),
        ("Sports", false, true),
        ("Off", false, false),
        ("Film", true, true),
    ] {
        db::table("channels")
            .insert(
                Values::new()
                    .set("title", title)
                    .set("name", title)
                    .set("url", "https://example.com/stream")
                    .set("is_vod", is_vod)
                    .set("enabled", enabled)
                    .set("playlist_id", playlist_id)
                    .set("user_id", user_id),
            )
            .await?;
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
    Ok(Fixture { uuid })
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
