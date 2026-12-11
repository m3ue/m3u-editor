//! The UI's shell: signing in and out, the dashboard, the translations, and the panel's pages
//! that aren't ported yet.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;

async fn user(email: &str, two_factor: bool) -> laravel::Result<User> {
    let password = laravel::hash::make("secret-password").await?;
    let mut values = Values::new()
        .set("name", "Taylor Otwell")
        .set("email", email)
        .set("password", password.as_str())
        .set("is_admin", true)
        .set("created_at", laravel::now())
        .set("updated_at", laravel::now());
    if two_factor {
        values = values.set("app_authentication_secret", "encrypted-secret");
    }
    let id: i64 = db::table("users").insert_get_id(values, "id").await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

#[laravel::test]
async fn guests_are_sent_to_sign_in(app: Application) -> laravel::Result<()> {
    app.get("/").await.assert_redirect_to("/login");
    app.get("/login")
        .await
        .assert_ok()
        .assert_inertia()
        .component("auth/Login");
    Ok(())
}

#[laravel::test]
async fn users_sign_in_with_their_editor_password(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;

    app.post("/login")
        .form([("login", "taylor@example.com"), ("password", "wrong")])
        .await
        .assert_guest();
    app.post("/login")
        .form([("login", "taylor@example.com"), ("password", "secret-password")])
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);
    Ok(())
}

#[laravel::test]
async fn users_sign_in_with_their_username_too(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;

    app.post("/login")
        .from("/login")
        .form([("login", "Taylor Otwell"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["login"])
        .assert_guest();
    app.post("/login")
        .form([("login", "Taylor Otwell"), ("password", "secret-password")])
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);
    Ok(())
}

#[laravel::test]
async fn two_factor_users_are_pointed_to_the_panel(app: Application) -> laravel::Result<()> {
    user("mfa@example.com", true).await?;

    app.post("/login")
        .from("/login")
        .form([("login", "mfa@example.com"), ("password", "secret-password")])
        .await
        .assert_redirect_back_with_errors(&["login"])
        .assert_guest();
    Ok(())
}

#[laravel::test]
async fn the_dashboard_counts_the_user_s_own_records(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    let other = user_id_of("other@example.com").await?;
    for owner in [user.id, user.id, other] {
        db::table("playlists")
            .insert(
                Values::new()
                    .set("name", "Playlist")
                    .set("uuid", format!("uuid-{owner}-{}", laravel::str::random(8)))
                    .set("url", "http://provider.test/playlist.m3u")
                    .set("user_id", owner),
            )
            .await?;
    }

    app.get("/")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .component("Dashboard")
        .equals("playlists", 2)
        .equals("channels", 0)
        .equals("user.email", "taylor@example.com")
        .equals("locale", "en")
        .missing("user.password");
    Ok(())
}

async fn user_id_of(email: &str) -> laravel::Result<i64> {
    Ok(user(email, false).await?.id)
}

#[laravel::test]
async fn signing_out_goes_back_to_the_sign_in_page(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    app.post("/logout")
        .acting_as(&user)
        .await
        .assert_redirect_to("/login")
        .assert_guest();
    Ok(())
}

#[laravel::test]
async fn pages_not_ported_yet_say_so(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    app.get("/epgs").await.assert_redirect_to("/login");

    // Three segments too, which the Xtream stream route would otherwise take
    for page in [
        "/epgs",
        "/custom-playlists/12/edit?tab=output",
        "/series/4/edit",
        "/networks/create",
    ] {
        app.get(page)
            .acting_as(&user)
            .await
            .assert_ok()
            .assert_inertia()
            .component("NotPorted");
    }

    // The editor's own routes under those paths go back to PHP, for guests too
    app.get("/epgs/abc/epg.xml")
        .await
        .assert_header("x-accel-redirect", "/@php");
    app.get("/networks/abc/playlist.m3u")
        .await
        .assert_header("x-accel-redirect", "/@php");
    Ok(())
}

#[laravel::test]
async fn unknown_locales_have_no_translations(app: Application) -> laravel::Result<()> {
    app.get("/lang/..%2Fsecrets.json").await.assert_not_found();
    app.get("/lang/xx.json").await.assert_not_found();
    Ok(())
}

#[laravel::test]
async fn the_cron_helper_describes_and_previews_a_schedule(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    app.get("/cron-helper?expression=0%20*/6%20*%20*%20*")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("valid", true)
        .assert_json_path("description", "Every 6 hours")
        .assert_json_count_at("runs", 5)
        .assert_json_path_where("runs.0", |run: String| run.contains(" at ") && run.ends_with(":00"));
    app.get("/cron-helper?expression=nope")
        .acting_as(&user)
        .await
        .assert_json_path("valid", false)
        .assert_json_path("description", "Format: minute  hour  day  month  weekday")
        .assert_json_count_at("runs", 0);
    Ok(())
}
