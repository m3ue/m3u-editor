//! The UI's shell: signing in and out, the dashboard, the translations, and the panel's pages
//! that aren't ported yet.

use app::models::User;
use app::support::php_cache;
use laravel::db::{self, Values, col};
use laravel::http::client;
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
        let secret = laravel_fortify::Fortify::encrypt("JBSWY3DPEHPK3PXP").await?;
        let codes = laravel_fortify::Fortify::encrypt(r#"["first-code-1234","second-code-5678"]"#).await?;
        values = values
            .set("two_factor_secret", secret.as_str())
            .set("two_factor_recovery_codes", codes.as_str())
            .set("two_factor_confirmed_at", laravel::now());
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
async fn a_wrong_password_gets_the_editor_s_message(app: Application) -> laravel::Result<()> {
    user("taylor@example.com", false).await?;

    app.post("/login")
        .from("/login")
        .form([("login", "taylor@example.com"), ("password", "wrong")])
        .await
        .assert_redirect_back_with_errors(&["login"])
        .assert_invalid_messages(&[("login", "Invalid login or password. Please try again.")]);
    Ok(())
}

#[laravel::test]
async fn two_factor_users_answer_the_challenge(app: Application) -> laravel::Result<()> {
    let user = user("mfa@example.com", true).await?;

    let challenged = app
        .post("/login")
        .form([("login", "mfa@example.com"), ("password", "secret-password")])
        .await;
    challenged.assert_redirect_to("/two-factor-challenge").assert_guest();
    app.get("/two-factor-challenge")
        .with_cookies_from(&challenged)
        .await
        .assert_ok()
        .assert_inertia()
        .component("auth/TwoFactorChallenge");
    app.post("/two-factor-challenge")
        .with_cookies_from(&challenged)
        .form([("code", "000000")])
        .await
        .assert_redirect_to("/two-factor-challenge")
        .assert_guest();
    app.post("/two-factor-challenge")
        .with_cookies_from(&challenged)
        .form([("recovery_code", "second-code-5678")])
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&user);

    // The recovery code is spent
    let user = User::query().find(user.id).await?.or_abort(404)?;
    let codes = laravel_fortify::TwoFactorAuthenticatable::recovery_codes(&user).await?;
    assert_eq!(codes.len(), 2);
    assert!(!codes.contains(&"second-code-5678".to_owned()));
    Ok(())
}

#[laravel::test]
async fn the_challenge_sends_guests_without_a_password_to_sign_in(app: Application) -> laravel::Result<()> {
    app.get("/two-factor-challenge").await.assert_redirect_to("/login");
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

    let _http = client::fake()
        .with(
            "raw.githubusercontent.com/*/pubspec.yaml",
            client::response().body("name: m3u_tv\nversion: 1.4.2+55\n".to_owned()),
        )
        .with(
            "raw.githubusercontent.com/*/config/editor.json",
            client::response().json(serde_json::json!({
                "version": "9.9.9",
                "dev_version": "9.9.9-dev",
                "experimental_version": "9.9.9-exp",
                "repo": "m3ue/m3u-editor",
                "tv_repo": "m3ue/m3u-tv",
                "tv_releases_url": "https://m3ue.sparkison.dev/tv",
                "support_url": "https://ko-fi.com/sparkison",
            })),
        );
    php_cache::put("app.tvRemoteVersion", &serde_json::Value::Null, 0).await;
    php_cache::put("app.remoteVersion", &serde_json::Value::Null, 0).await;
    db::table("users")
        .filter(col("id").eq(user.id))
        .update(Values::new().set("is_admin", false))
        .await?;
    let user = User::query()
        .filter(col("id").eq(user.id))
        .first()
        .await?
        .or_abort(404)?;

    app.get("/")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .component("Dashboard")
        .equals("stats.0.key", "sources")
        .equals("stats.0.value", 2)
        .equals("stats.0.url", "/playlists")
        .equals("stats.1.label", "Live TV")
        .equals("stats.1.value", 0)
        .equals("stats.2.label", "Movies")
        .equals("apps.tv.latest", "")
        .equals("apps.tv.settings_url", serde_json::Value::Null)
        // Only admins see the status and the editor's version
        .equals("attention", serde_json::Value::Null)
        .equals("apps.editor", serde_json::Value::Null)
        .equals("user.email", "taylor@example.com")
        .equals("locale", "en")
        .missing("user.password")
        // The versions GitHub has come after the page
        .missing("checked_apps")
        .load_deferred_props()
        .await
        .equals("checked_apps.tv.latest", "1.4.2")
        .equals("checked_apps.editor", serde_json::Value::Null);

    // An admin's: an auto-sync source that hasn't synced needs a look
    db::table("users")
        .filter(col("id").eq(user.id))
        .update(Values::new().set("is_admin", true))
        .await?;
    db::table("playlists")
        .filter(col("user_id").eq(user.id))
        .update(Values::new().set("auto_sync", true))
        .await?;
    let admin = User::query()
        .filter(col("id").eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    app.get("/")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("attention", 1)
        .equals("attention.0.key", "stale")
        .equals("attention.0.label", "2 auto-sync sources have not synced in 48h+")
        .equals("apps.tv.settings_url", "/settings/tv-app")
        .load_deferred_props()
        .await
        .equals("checked_apps.editor.latest", "9.9.9")
        .equals("checked_apps.editor.update_available", true);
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
    app.get("/devices/create").await.assert_redirect_to("/login");

    // Three segments too, which the Xtream stream route would otherwise take
    for page in ["/devices/12/edit?tab=output", "/devices/4/edit", "/devices/create"] {
        app.get(page)
            .acting_as(&user)
            .await
            .assert_ok()
            .assert_inertia()
            .component("NotPorted");
    }

    // The editor's own routes under those paths are answered here, for guests too: an id
    // that can't be one is the query error PHP's binding hits
    app.get("/epgs/abc/epg.xml")
        .await
        .assert_status(500)
        .assert_header_missing("x-accel-redirect");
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

#[laravel::test]
async fn the_regex_tester_tries_a_pattern_on_samples_as_php_does(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    let test = |query: &str| app.get(format!("/regex-tester?{query}")).acting_as(&user);

    test("pattern=%20%20&samples=a")
        .await
        .assert_ok()
        .assert_json_count_at("results", 0);
    // A "0" line is a sample, blank lines aren't
    test("pattern=%5E0%24&flags=u&replacement=zero&samples=0%0A%20%20%0A00%0A1")
        .await
        .assert_json_count_at("results", 3)
        .assert_json_path("results.0.matches", true)
        .assert_json_path("results.0.output", "zero")
        .assert_json_path("results.1.matches", false);
    test("pattern=%5E(US%7CUK)%3A%5Cs*&flags=ui&samples=us%3A%20BBC%20One%0APlain%20Channel")
        .await
        .assert_json_path("results.0.matches", true)
        .assert_json_path("results.0.output", "BBC One")
        .assert_json_path("results.1.output", "Plain Channel");
    test("pattern=%5Bunclosed&flags=ui&samples=test")
        .await
        .assert_json_path("error", "Invalid regex: Internal error")
        .assert_json_count_at("results", 0);
    Ok(())
}

#[laravel::test]
async fn the_regex_tester_loads_the_users_own_samples(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    let other = user_named("other@example.com").await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id),
            "id",
        )
        .await?;
    for (owner, title, is_vod) in [
        (user.id, "Live Channel", false),
        (user.id, "Vod Channel", true),
        (other, "Someone Else", false),
    ] {
        db::table("channels")
            .insert(
                Values::new()
                    .set("name", title)
                    .set("title", title)
                    .set("is_vod", is_vod)
                    .set("user_id", owner)
                    .set("playlist_id", playlist),
            )
            .await?;
    }
    db::table("groups")
        .insert(
            Values::new()
                .set("name", "Live Group")
                .set("name_internal", "Live Group")
                .set("type", "live")
                .set("user_id", user.id)
                .set("playlist_id", playlist),
        )
        .await?;

    let samples = |context: &str| {
        app.get(format!("/regex-tester/samples?context={context}"))
            .acting_as(&user)
    };
    samples("channels")
        .await
        .assert_ok()
        .assert_json(serde_json::json!(["Live Channel"]));
    samples("vod_channels")
        .await
        .assert_json(serde_json::json!(["Vod Channel"]));
    samples("groups").await.assert_json(serde_json::json!(["Live Group"]));
    samples("vod_groups").await.assert_json(serde_json::json!([]));
    samples("nope").await.assert_json(serde_json::json!([]));
    Ok(())
}

async fn user_named(email: &str) -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused"),
            "id",
        )
        .await
}

#[laravel::test]
async fn the_old_playlist_viewer_sends_viewers_to_m3u_tv(app: Application) -> laravel::Result<()> {
    let uuid = laravel::str::uuid().to_string();
    app.get(format!("/playlist/v/{uuid}"))
        .await
        .assert_redirect_to("/m3u-tv/");
    app.get(format!("/playlist/v/{uuid}/vod/12"))
        .await
        .assert_redirect_to("/m3u-tv/");
    Ok(())
}

#[laravel::test]
async fn the_dashboard_charts_the_user_s_own_watch_time_and_syncs(app: Application) -> laravel::Result<()> {
    let user = user("taylor@example.com", false).await?;
    let other = user_id_of("other@example.com").await?;
    let timezone = app::support::app_time::timezone(None);
    let at = |hours_ago: i64| {
        app::support::app_time::column(
            app::support::app_time::instant() - laravel::time::ToSpan::hours(hours_ago),
            &timezone,
        )
        .to_string()
    };
    let today = app::support::app_time::instant()
        .to_zoned_datetime(timezone.clone())
        .date()
        .to_string();
    for (owner, title, kind, minutes, started) in [
        (user.id, "News 24", "live", 90, 0),
        (user.id, "News 24", "live", 30, 0),
        (user.id, "The Movie", "vod", 45, 0),
        (user.id, "Old Show", "episode", 60, 24 * 120),
        (other, "Elsewhere", "live", 600, 0),
    ] {
        db::table("stream_watch_sessions")
            .insert(
                Values::new()
                    .set("user_id", owner)
                    .set("content_type", kind)
                    .set("title", title)
                    .set("proxy_stream_id", "stream")
                    .set("proxy_client_id", "client")
                    .set("started_at", at(started))
                    .set("duration_seconds", minutes * 60),
            )
            .await?;
    }
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Playlist")
                .set("uuid", "uuid-charts")
                .set("url", "http://provider.test/playlist.m3u")
                .set("user_id", user.id),
            "id",
        )
        .await?;
    for status in ["completed", "completed", "failed", "running"] {
        db::table("sync_runs")
            .insert(
                Values::new()
                    .set("playlist_id", playlist_id)
                    .set("user_id", user.id)
                    .set("status", status)
                    .set("phases", "[]")
                    .set("phase_statuses", "{}")
                    .set("context", "{}")
                    .set("created_at", at(0)),
            )
            .await?;
    }

    app.get("/")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        // Watch History is off, so the page doesn't draw the watch charts
        .equals("charts.watch_history_url", serde_json::Value::Null)
        .has_count("charts.watch", 90)
        .equals("charts.watch.89.date", today.as_str())
        .equals("charts.watch.89.live", 120)
        .equals("charts.watch.89.vod", 45)
        .equals("charts.watch.89.episode", 0)
        .equals("charts.syncs.89.completed", 2)
        .equals("charts.syncs.89.failed", 1)
        // The last 30 days' titles, most watched first, without another user's or older ones
        .has_count("charts.top_titles", 2)
        .equals("charts.top_titles.0.title", "News 24")
        .equals("charts.top_titles.0.minutes", 120)
        .equals("charts.top_titles.1.content_type", "vod");

    // While the proxy records Watch History, the page links it
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "proxy_track_watch_history")
                    .set("locked", false)
                    .set("payload", serde_json::json!(true)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.get("/")
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("charts.watch_history_url", "/watch-history");
    Ok(())
}
