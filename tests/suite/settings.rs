//! Settings: admins only, each page filled from the `general` settings and saving them back.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, is_admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Settings Tester")
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn setting(name: &str, payload: Value, locked: bool) -> laravel::Result<()> {
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("locked", locked)
                    .set("payload", payload),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

/// Replaces a setting a test (or an earlier request) already saved.
async fn resetting(name: &str, payload: Value) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .delete()
        .await?;
    setting(name, payload, false).await
}

async fn stored(name: &str) -> laravel::Result<Option<Value>> {
    #[derive(db::FromRow)]
    struct Row {
        payload: Value,
    }
    let row: Option<Row> = db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .select(["payload"])
        .first()
        .await?;
    Ok(row.map(|row| row.payload))
}

#[laravel::test]
async fn admins_edit_the_general_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    setting("date_format", json!("d.m.Y"), false).await?;
    setting("privacy_mode", json!(false), false).await?;
    setting("xtream_api_message", json!("locked message"), true).await?;
    setting(
        "xtream_api_details",
        json!({"http_port": 8080, "https_port": null}),
        false,
    )
    .await?;

    app.get("/settings").acting_as(&member).await.assert_forbidden();
    app.get("/settings/general").acting_as(&member).await.assert_forbidden();
    app.get("/settings")
        .acting_as(&admin)
        .await
        .assert_redirect_to("/settings/general");
    app.get("/settings/general")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("page", "general")
        .equals("form.values.date_format_preset", "__custom__")
        .equals("form.values.date_format_custom", "d.m.Y")
        .equals("form.values.xtream_http_port", 8080)
        .equals("form.values.show_queue_indicator", true)
        .equals("form.values.allow_private_addresses", false)
        .equals("form.values.allow_private_sources", false)
        .equals(
            "form.tabs.0.sections.3.fields.1.input.options.0.label",
            "Default - 2024-01-15 14:30:00",
        );

    app.put("/settings/general")
        .acting_as(&admin)
        .json(json!({"date_format_preset": "__custom__", "date_format_custom": "!!"}))
        .await
        .assert_invalid(&["date_format_custom"]);

    app.put("/settings/general")
        .acting_as(&admin)
        .json(json!({
            "privacy_mode": true,
            "date_format_preset": "d/m/Y H:i",
            "date_format_custom": "ignored",
            "xtream_http_port": null,
            "xtream_https_port": 8443,
            "xtream_api_message": "changed",
            "allowed_urls": ["*.example.com*"],
            "allow_private_addresses": true,
            "allow_private_sources": true,
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("privacy_mode").await?, Some(json!(true)));
    assert_eq!(stored("date_format").await?, Some(json!("d/m/Y H:i")));
    assert_eq!(
        stored("xtream_api_details").await?,
        Some(json!({"http_port": null, "https_port": 8443}))
    );
    assert_eq!(stored("allowed_urls").await?, Some(json!(["*.example.com*"])));
    assert_eq!(stored("allow_private_addresses").await?, Some(json!(true)));
    assert_eq!(stored("allow_private_sources").await?, Some(json!(true)));
    // A locked property keeps its value, and a field the form didn't send keeps its default
    assert_eq!(stored("xtream_api_message").await?, Some(json!("locked message")));
    assert_eq!(stored("show_queue_indicator").await?, Some(json!(true)));

    // A custom format left empty saves the default
    app.put("/settings/general")
        .acting_as(&admin)
        .json(json!({"date_format_preset": "__custom__", "date_format_custom": ""}))
        .await
        .assert_redirect();
    assert_eq!(stored("date_format").await?, Some(json!("Y-m-d H:i:s")));

    app.put("/settings/general")
        .acting_as(&member)
        .json(json!({"privacy_mode": false}))
        .await
        .assert_forbidden();
    Ok(())
}

/// The Proxy page a test's redirect goes back to, with the toast it flashed.
async fn proxy_page_after(
    app: &Application,
    user: &User,
    response: &laravel::testing::TestResponse,
) -> laravel::inertia::AssertablePage {
    response.assert_redirect();
    app.get("/settings/proxy")
        .acting_as(user)
        .with_cookies_from(response)
        .await
        .assert_ok()
        .assert_inertia()
}

#[laravel::test]
async fn admins_edit_the_proxy_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    let mine: i64 = db::table("stream_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", admin.id)
                .set("name", "Mine")
                .set("args", "-c copy")
                .set("format", "ts")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    let theirs: i64 = db::table("stream_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", member.id)
                .set("name", "Theirs")
                .set("args", "-c copy")
                .set("format", "ts")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    setting("default_stream_profile_id", json!(mine), false).await?;

    app.get("/settings/proxy").acting_as(&member).await.assert_forbidden();
    app.get("/settings/proxy")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.default_stream_profile_id", mine.to_string().as_str())
        // The editor's default, stored whole
        .equals("form.values.silence_threshold_db", -50)
        .equals("form.values.proxy_normalization_encoder", "cpu")
        .equals("header_actions.0.name", "test_connection");

    // Advanced failover needs the Resolver URL
    app.put("/settings/proxy")
        .acting_as(&admin)
        .json(json!({"enable_failover_resolver": true, "failover_resolver_url": ""}))
        .await
        .assert_invalid(&["failover_resolver_url"]);
    // Watch history needs webhooks that reach the editor
    app.put("/settings/proxy")
        .acting_as(&admin)
        .json(json!({"proxy_track_watch_history": true, "proxy_watch_history_retention_days": 30}))
        .await
        .assert_invalid(&["proxy_track_watch_history"]);

    app.put("/settings/proxy")
        .acting_as(&admin)
        .json(json!({
            "url_override": "",
            "enable_failover_resolver": true,
            "failover_resolver_url": "http://editor.test:36400",
            "silence_threshold_db": -42.5,
            "proxy_normalization_encoder": "qsv",
            "default_stream_profile_id": theirs.to_string(),
            "default_vod_stream_profile_id": mine.to_string(),
            "max_concurrent_floating_players": null,
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("silence_threshold_db").await?, Some(json!(-42.5)));
    assert_eq!(stored("proxy_normalization_encoder").await?, Some(json!("qsv")));
    assert_eq!(
        stored("failover_resolver_url").await?,
        Some(json!("http://editor.test:36400"))
    );
    assert_eq!(stored("default_stream_profile_id").await?, Some(Value::Null));
    assert_eq!(stored("default_vod_stream_profile_id").await?, Some(json!(mine)));

    // The resolver and webhook tests ask the proxy
    let webhook = "http://editor.test:36400/api/m3u-proxy/webhooks";
    let http = laravel::http::client::fake()
        .with(
            "*/test-connection",
            json!({"success": true, "message": "ok", "url_tested": "http://editor.test:36400/up"}),
        )
        .with("*/webhooks/test*", json!({"success": true}))
        .with("*/webhooks", json!({"webhooks": [{"url": webhook}]}))
        .prevent_stray_requests();
    let response = app
        .post("/settings/proxy/test-resolver")
        .acting_as(&admin)
        .from("/settings/proxy")
        .json(json!({"failover_resolver_url": "http://editor.test:36400/"}))
        .await;
    proxy_page_after(&app, &admin, &response)
        .await
        .flash("toast.message", "Connection Successful");
    let response = app
        .post("/settings/proxy/test-webhooks")
        .acting_as(&admin)
        .from("/settings/proxy")
        .await;
    proxy_page_after(&app, &admin, &response)
        .await
        .flash("toast.message", "Webhooks are working");
    assert!(
        http.sent()
            .iter()
            .any(|request| request.url().contains("/webhooks/test?webhook_url="))
    );

    // Now watch history can be turned on
    app.put("/settings/proxy")
        .acting_as(&admin)
        .json(json!({"proxy_track_watch_history": true, "proxy_watch_history_retention_days": 14}))
        .await
        .assert_redirect();
    assert_eq!(stored("proxy_track_watch_history").await?, Some(json!(true)));
    assert_eq!(stored("proxy_watch_history_retention_days").await?, Some(json!(14)));
    Ok(())
}

#[laravel::test]
async fn admins_manage_the_tv_app_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    let mine: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Living Room")
                .set("uuid", "mine")
                .set("user_id", admin.id),
            "id",
        )
        .await?;
    let theirs: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Theirs")
                .set("uuid", "theirs")
                .set("user_id", member.id),
            "id",
        )
        .await?;
    setting(
        "tv_notification_channels",
        json!([{"name": "general", "label": "General"}]),
        false,
    )
    .await?;
    app::support::php_cache::forget_many(&[app::tv_web_app::LATEST_CACHE_KEY.to_owned()]).await;
    let _http = laravel::http::client::fake()
        .with(
            "https://api.github.com/repos/*/releases/latest",
            json!({
                "html_url": "https://github.com/m3ue/m3u-tv/releases/tag/v1.2.0",
                "assets": [
                    {"name": "m3u-tv-v1.2.0-web.json", "browser_download_url": "https://github.com/m3ue/m3u-tv/releases/download/v1.2.0/m3u-tv-v1.2.0-web.json"},
                    {"name": "m3u-tv-v1.2.0-web.zip", "browser_download_url": "https://github.com/m3ue/m3u-tv/releases/download/v1.2.0/m3u-tv-v1.2.0-web.zip"},
                ],
            }),
        )
        .with(
            "https://github.com/m3ue/m3u-tv/releases/download/v1.2.0/m3u-tv-v1.2.0-web.json",
            json!({
                "version": "1.2.0",
                "build_number": "34",
                "archive": "m3u-tv-v1.2.0-web.zip",
                "archive_sha256": "a".repeat(64),
                // The tests have no editor version (`config/dev.php`), which is as old as ""
                "min_editor_version": "",
            }),
        )
        .prevent_stray_requests();

    app.get("/settings/tv-app").acting_as(&member).await.assert_forbidden();
    app.get("/settings/tv-app")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.tv_notification_channels.0.name", "general")
        .equals("form.tabs.0.sections.0.fields.1.input.content", "1.2.0 (build 34)")
        .equals(
            "form.tabs.0.sections.0.fields.2.input.actions.0.name",
            "install_web_app",
        )
        .equals(
            "header_actions.0.fields.1.input.options.0.value",
            mine.to_string().as_str(),
        );

    app.put("/settings/tv-app")
        .acting_as(&admin)
        .json(json!({"tv_notification_channels": [{"name": "Bad Slug", "label": ""}]}))
        .await
        .assert_invalid(&["tv_notification_channels.0.name"]);
    app.put("/settings/tv-app")
        .acting_as(&admin)
        .json(json!({
            "push_relay_enabled": false,
            "tv_notification_channels": [{"name": "dvr_done", "label": "DVR done"}, {"name": "general", "label": null}],
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("push_relay_enabled").await?, Some(json!(false)));
    assert_eq!(
        stored("tv_notification_channels").await?,
        Some(json!([{"name": "dvr_done", "label": "DVR done"}, {"name": "general", "label": null}]))
    );

    // A test notification reaches only the admin's own playlists
    let notification = |id: i64| {
        json!({
            "notifiable_type": "playlist",
            "notifiable_id": id.to_string(),
            "status": "success",
            "title": "Hello",
            "body": "",
            "channel": "general",
            "admin_only": true,
        })
    };
    app.post("/settings/tv-app/notify")
        .acting_as(&admin)
        .json(notification(theirs))
        .await
        .assert_redirect();
    app.post("/settings/tv-app/notify")
        .acting_as(&admin)
        .json(notification(mine))
        .await
        .assert_redirect();
    let sent: Vec<(i64, bool, String)> = db::table("tv_notifications")
        .select(["notifiable_id", "admin_only", "title"])
        .get()
        .await?;
    assert_eq!(sent, vec![(mine, true, "Hello".to_owned())]);

    // Installing runs in the background
    let queue = laravel::queue::fake().only::<app::jobs::InstallM3uTvWebApp>();
    app.post("/settings/tv-app/web-app/install")
        .acting_as(&admin)
        .await
        .assert_redirect();
    queue.assert_pushed_where::<app::jobs::InstallM3uTvWebApp>(|job| job.user_id == admin.id);
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_sync_options(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    let stream_file_setting = |owner: i64, kind: &'static str| {
        Values::new()
            .set("user_id", owner)
            .set("name", format!("{kind} files"))
            .set("type", kind)
            .set("created_at", laravel::now())
            .set("updated_at", laravel::now())
    };
    let mine: i64 = db::table("stream_file_settings")
        .insert_get_id(stream_file_setting(admin.id, "series"), "id")
        .await?;
    let vod: i64 = db::table("stream_file_settings")
        .insert_get_id(stream_file_setting(admin.id, "vod"), "id")
        .await?;

    app.get("/settings/sync").acting_as(&member).await.assert_forbidden();
    app.get("/settings/sync")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.provider_max_concurrent_requests", 2)
        .equals("form.values.invalidate_import_group_threshold", 50)
        .equals(
            "form.tabs.0.sections.2.fields.0.input.options.0.value",
            mine.to_string().as_str(),
        )
        .equals(
            "form.tabs.0.sections.3.fields.0.input.options.0.value",
            vod.to_string().as_str(),
        );

    app.put("/settings/sync")
        .acting_as(&admin)
        .json(json!({"provider_max_concurrent_requests": 0, "provider_request_delay_ms": 50}))
        .await
        .assert_invalid(&["provider_max_concurrent_requests", "provider_request_delay_ms"]);
    app.put("/settings/sync")
        .acting_as(&admin)
        .json(json!({
            "enable_provider_request_delay": true,
            "provider_max_concurrent_requests": 1,
            "provider_request_delay_ms": 1500,
            "invalidate_import": true,
            "invalidate_import_threshold": 250,
            "default_series_stream_file_setting_id": mine.to_string(),
            // A VOD setting isn't a series one
            "default_vod_stream_file_setting_id": mine.to_string(),
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("provider_request_delay_ms").await?, Some(json!(1500)));
    assert_eq!(stored("invalidate_import_threshold").await?, Some(json!(250)));
    assert_eq!(
        stored("default_series_stream_file_setting_id").await?,
        Some(json!(mine))
    );
    assert_eq!(stored("default_vod_stream_file_setting_id").await?, Some(Value::Null));
    Ok(())
}

/// A 1x1 PNG.
const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 31, 21, 196,
    137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 100, 96, 248, 95, 15, 0, 2, 135, 1, 128, 235, 71, 186, 146, 0, 0,
    0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[laravel::test]
async fn admins_edit_the_asset_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    setting("logo_placeholder_url", json!("assets/placeholders/old.png"), false).await?;
    setting(
        "episode_placeholder_url",
        json!("assets/placeholders/episode.png"),
        false,
    )
    .await?;
    setting("image_poster_width", json!(600), false).await?;

    app.get("/settings/assets").acting_as(&member).await.assert_forbidden();
    app.get("/settings/assets")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals(
            "form.values.logo_placeholder_url",
            "/storage/assets/placeholders/old.png",
        )
        .equals("form.values.image_poster_width", 600)
        .equals("form.values.image_optimization_enabled", true);

    app.put("/settings/assets")
        .acting_as(&admin)
        .json(json!({"image_poster_width": 5000, "image_quality": 0}))
        .await
        .assert_invalid(&["image_poster_width", "image_quality"]);
    // A text file named as an image isn't one
    app.post("/settings/assets")
        .acting_as(&admin)
        .attach(
            "logo_placeholder_url",
            laravel::http::client::Attachment::from_data(b"not an image".to_vec(), "logo.png"),
        )
        .form([("_method", "PUT")])
        .await
        .assert_invalid(&["logo_placeholder_url"]);

    app.post("/settings/assets")
        .acting_as(&admin)
        .attach(
            "logo_placeholder_url",
            laravel::http::client::Attachment::from_data(PNG.to_vec(), "logo.png"),
        )
        .form([
            ("_method", "PUT"),
            ("logo_repository_enabled", "1"),
            ("image_poster_width", "720"),
            ("remove_episode_placeholder_url", "1"),
        ])
        .await
        .assert_redirect();
    assert_eq!(stored("logo_repository_enabled").await?, Some(json!(true)));
    assert_eq!(stored("image_poster_width").await?, Some(json!(720)));
    assert_eq!(stored("episode_placeholder_url").await?, Some(Value::Null));
    let path = stored("logo_placeholder_url")
        .await?
        .and_then(|path| path.as_str().map(str::to_owned));
    let path = path.expect("a stored placeholder");
    assert!(path.starts_with("assets/placeholders/"), "{path}");
    assert!(laravel::storage::disk("public")?.exists(&path).await?);
    laravel::storage::disk("public")?.delete(&path).await?;

    app.post("/settings/assets/clear-logo-cache")
        .acting_as(&member)
        .await
        .assert_forbidden();
    app.post("/settings/assets/clear-expired-logo-cache")
        .acting_as(&admin)
        .await
        .assert_redirect();
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_backup_smtp_and_api_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;
    setting("auto_backup_database", json!(true), false).await?;
    setting("auto_backup_database_schedule", json!("0 3 * * *"), false).await?;
    setting("smtp_host", json!("smtp.example.test"), false).await?;
    setting("smtp_port", json!(587), false).await?;

    for page in ["/settings/backups", "/settings/smtp", "/settings/api"] {
        app.get(page).acting_as(&member).await.assert_forbidden();
    }
    app.get("/settings/backups")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.auto_backup_database_schedule", "0 3 * * *")
        .equals("form.values.auto_backup_database_max_backups", 5);
    app.put("/settings/backups")
        .acting_as(&admin)
        .json(json!({"auto_backup_database_schedule": "0 0 31 2 *", "auto_backup_database_max_backups": -1}))
        .await
        .assert_invalid(&["auto_backup_database_schedule", "auto_backup_database_max_backups"]);
    app.put("/settings/backups")
        .acting_as(&admin)
        .json(json!({"auto_backup_database": true, "auto_backup_database_schedule": "30 2 * * *", "auto_backup_database_max_backups": 10}))
        .await
        .assert_redirect();
    assert_eq!(
        stored("auto_backup_database_schedule").await?,
        Some(json!("30 2 * * *"))
    );
    assert_eq!(stored("auto_backup_database_max_backups").await?, Some(json!(10)));

    app.get("/settings/smtp")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.smtp_host", "smtp.example.test")
        .equals("form.values.smtp_port", 587);
    // A username needs its password, and the port its host
    app.put("/settings/smtp")
        .acting_as(&admin)
        .json(json!({"smtp_host": null, "smtp_port": 25, "smtp_username": "mailer", "smtp_password": null, "smtp_from_address": "nope"}))
        .await
        .assert_invalid(&["smtp_host", "smtp_password", "smtp_from_address"]);
    app.put("/settings/smtp")
        .acting_as(&admin)
        .json(json!({"smtp_host": "mail.example.test", "smtp_port": 465, "smtp_encryption": "ssl", "smtp_from_address": "editor@example.test"}))
        .await
        .assert_redirect();
    assert_eq!(stored("smtp_host").await?, Some(json!("mail.example.test")));
    assert_eq!(stored("smtp_port").await?, Some(json!(465)));
    assert_eq!(stored("smtp_encryption").await?, Some(json!("ssl")));
    // The test email checks the entered values, not the saved ones
    let response = app
        .post("/settings/smtp/test-email")
        .acting_as(&admin)
        .from("/settings/smtp")
        .json(json!({"smtp_host": "", "smtp_port": 465, "to_email": "me@example.test"}))
        .await;
    response.assert_redirect();
    app.get("/settings/smtp")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Missing SMTP Fields");
    // A malformed recipient names the field, not the rule's key
    let response = app
        .post("/settings/smtp/test-email")
        .acting_as(&admin)
        .from("/settings/smtp")
        .json(json!({
            "smtp_host": "smtp.example.test",
            "smtp_port": 465,
            "smtp_from_address": "from@example.test",
            "to_email": "bad-address",
        }))
        .await;
    response.assert_redirect();
    app.get("/settings/smtp")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Error Sending Test Email")
        .flash(
            "toast.description",
            "The To Email Address field must be a valid email address.",
        );

    app.put("/settings/api")
        .acting_as(&admin)
        .json(json!({"show_api_docs": true}))
        .await
        .assert_redirect();
    assert_eq!(stored("show_api_docs").await?, Some(json!(true)));
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_cache_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    setting("enable_cache", json!(true), false).await?;

    app.get("/settings/cache")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.enable_cache", true)
        .equals("form.values.cache_retention_mode", "automatic")
        .equals("header_actions.0.url", "/cached-downloads");
    app.put("/settings/cache")
        .acting_as(&admin)
        .json(json!({"cache_retention_mode": "forever"}))
        .await
        .assert_invalid(&["cache_retention_mode"]);
    app.put("/settings/cache")
        .acting_as(&admin)
        .json(json!({"enable_cache": false, "cache_retention_mode": "manual", "default_share_cache_across_playlists": true}))
        .await
        .assert_redirect();
    assert_eq!(stored("enable_cache").await?, Some(json!(false)));
    assert_eq!(stored("cache_retention_mode").await?, Some(json!("manual")));
    assert_eq!(stored("default_share_cache_across_playlists").await?, Some(json!(true)));
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_integration_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    setting("tmdb_language", json!("de-DE"), false).await?;
    setting("sports_espn_enabled", json!(true), false).await?;
    setting("sports_league_ids", Value::Null, false).await?;
    let _http = laravel::http::client::fake()
        .with("https://api.themoviedb.org/3/configuration*", json!({"images": {}}))
        .with(
            "https://espn.example.test/*",
            json!({"events": [{"id": "1"}, {"id": "2"}]}),
        )
        .prevent_stray_requests();

    app.get("/settings/integrations")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Edit")
        .equals("form.values.tmdb_language", "de-DE")
        .equals("form.values.tmdb_rate_limit", 40)
        .equals("form.values.sports_league_ids", json!([]))
        .equals("form.tabs.3.name", "sports");

    app.put("/settings/integrations")
        .acting_as(&admin)
        .json(json!({"tmdb_confidence_threshold": 20, "sports_tsdb_enabled": true, "sports_tsdb_api_key": null}))
        .await
        .assert_invalid(&["tmdb_confidence_threshold", "sports_tsdb_api_key"]);
    app.put("/settings/integrations")
        .acting_as(&admin)
        .json(json!({"sports_tsdb_enabled": true, "sports_tsdb_api_key": "123"}))
        .await
        .assert_invalid(&["sports_tsdb_api_key"]);
    app.put("/settings/integrations")
        .acting_as(&admin)
        .json(json!({
            "tmdb_rate_limit": 20,
            "stream_file_sync_name_filter_patterns": ["EN - "],
            "mediaflow_proxy_port": 8888,
            "sports_league_ids": ["football:nfl"],
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("tmdb_rate_limit").await?, Some(json!(20)));
    assert_eq!(
        stored("stream_file_sync_name_filter_patterns").await?,
        Some(json!(["EN - "]))
    );
    assert_eq!(stored("mediaflow_proxy_port").await?, Some(json!("8888")));
    assert_eq!(stored("sports_league_ids").await?, Some(json!(["football:nfl"])));

    let response = app
        .post("/settings/integrations/test-tmdb")
        .acting_as(&admin)
        .from("/settings/integrations")
        .json(json!({"tmdb_api_key": "key"}))
        .await;
    response.assert_redirect();
    app.get("/settings/integrations")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Connection Successful");
    let response = app
        .post("/settings/integrations/test-espn")
        .acting_as(&admin)
        .from("/settings/integrations")
        .json(json!({"sports_espn_api_url": "https://espn.example.test/"}))
        .await;
    response.assert_redirect();
    app.get("/settings/integrations")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash(
            "toast.description",
            "The sports API answered with 2 NFL games for today.",
        );
    // The free key never reaches TheSportsDB
    let response = app
        .post("/settings/integrations/test-tsdb")
        .acting_as(&admin)
        .from("/settings/integrations")
        .json(json!({"sports_tsdb_api_key": "123"}))
        .await;
    app.get("/settings/integrations")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Connection Failed");
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_copilot_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    setting("copilot_api_key", json!("sk-saved"), false).await?;
    // A built-in tool an older version saved isn't offered
    setting(
        "copilot_global_tools",
        json!([
            "App\\Filament\\CopilotTools\\SearchDocsTool",
            "App\\Filament\\CopilotTools\\NavigateTool"
        ]),
        false,
    )
    .await?;

    app.get("/settings/ai-copilot")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals(
            "form.values.copilot_global_tools",
            json!(["App\\Filament\\CopilotTools\\SearchDocsTool"]),
        )
        .equals("form.values.copilot_quick_actions", json!([]));
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({"copilot_enabled": true, "copilot_provider": null}))
        .await
        .assert_invalid(&["copilot_provider"]);
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({"copilot_enabled": true, "copilot_provider": "openai", "copilot_quick_actions": [{"label": "Find"}]}))
        .await
        .assert_invalid(&["copilot_quick_actions.0.prompt"]);
    // A blank key keeps the saved one
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({
            "copilot_enabled": true,
            "copilot_provider": "anthropic",
            "copilot_api_key": "",
            "copilot_quick_actions": [{"label": "Find", "prompt": "Find a channel."}],
        }))
        .await
        .assert_redirect();
    assert_eq!(stored("copilot_provider").await?, Some(json!("anthropic")));
    assert_eq!(stored("copilot_api_key").await?, Some(json!("sk-saved")));
    assert_eq!(
        stored("copilot_quick_actions").await?,
        Some(json!([{"label": "Find", "prompt": "Find a channel."}]))
    );

    // A provider the old panel listed on its own shows as OpenAI-compatible at its URL
    resetting("copilot_provider", json!("groq")).await?;
    resetting("copilot_model", Value::Null).await?;
    app.get("/settings/ai-copilot")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .equals("form.values.copilot_provider", json!("openai"))
        .equals("form.values.copilot_model", json!("llama-3.3-70b-versatile"))
        .equals("form.values.copilot_url", json!("https://api.groq.com/openai/v1"));
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({"copilot_enabled": true, "copilot_provider": "groq"}))
        .await
        .assert_invalid(&["copilot_provider"]);
    // A self-hosted OpenAI-compatible server needs no key; OpenAI's own API does
    resetting("copilot_api_key", Value::Null).await?;
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({"copilot_enabled": true, "copilot_provider": "openai", "copilot_url": "http://localhost:1234/v1"}))
        .await
        .assert_redirect();
    app.put("/settings/ai-copilot")
        .acting_as(&admin)
        .json(json!({"copilot_enabled": true, "copilot_provider": "openai", "copilot_url": null}))
        .await
        .assert_invalid(&["copilot_api_key"]);
    Ok(())
}

#[laravel::test]
async fn admins_edit_the_alert_settings(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let _http = laravel::http::client::fake()
        .with(
            "https://hooks.slack.example.test/services/down",
            laravel::http::client::response().status(503),
        )
        .with("https://hooks.slack.example.test/*", json!({}))
        .prevent_stray_requests();

    app.get("/settings/alerts")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.subscription_expiry_warning_days", 7)
        .equals("form.tabs.4.name", "additional");
    app.put("/settings/alerts")
        .acting_as(&admin)
        .json(json!({"email_alerts_enabled": true, "email_alerts_recipients": ["not-an-email"], "subscription_expiry_warning_days": 400}))
        .await
        .assert_invalid(&["email_alerts_recipients.0", "subscription_expiry_warning_days"]);
    app.put("/settings/alerts")
        .acting_as(&admin)
        .json(json!({
            "slack_alerts_enabled": true,
            "slack_webhook_url": "https://hooks.slack.example.test/services/a",
            "email_alerts_enabled": true,
            "email_alerts_recipients": ["ops@example.test"],
            "subscription_expiry_warning_days": 14,
        }))
        .await
        .assert_redirect();
    assert_eq!(
        stored("email_alerts_recipients").await?,
        Some(json!(["ops@example.test"]))
    );
    assert_eq!(stored("subscription_expiry_warning_days").await?, Some(json!(14)));

    let response = app
        .post("/settings/alerts/test-slack")
        .acting_as(&admin)
        .from("/settings/alerts")
        .json(json!({"slack_webhook_url": "https://hooks.slack.example.test/services/a"}))
        .await;
    response.assert_redirect();
    app.get("/settings/alerts")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Test Alert Sent");
    // A webhook that refuses the alert fails the test
    let response = app
        .post("/settings/alerts/test-slack")
        .acting_as(&admin)
        .from("/settings/alerts")
        .json(json!({"slack_webhook_url": "https://hooks.slack.example.test/services/down"}))
        .await;
    app.get("/settings/alerts")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "Failed to Send Alert");
    // No SMTP server set up (the default is a placeholder host)
    setting("smtp_host", json!(""), false).await?;
    let response = app
        .post("/settings/alerts/test-email")
        .acting_as(&admin)
        .from("/settings/alerts")
        .json(json!({"email_alerts_recipients": ["ops@example.test"]}))
        .await;
    app.get("/settings/alerts")
        .acting_as(&admin)
        .with_cookies_from(&response)
        .await
        .assert_inertia()
        .flash("toast.message", "SMTP Not Configured");
    Ok(())
}

#[laravel::test]
async fn admins_arrange_the_sidebar_for_everyone(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true).await?;
    let member = user("member@example.com", false).await?;

    app.get("/settings/navigation")
        .acting_as(&member)
        .await
        .assert_forbidden();
    app.get("/settings/navigation")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("settings/Navigation")
        .equals("layout", Value::Null)
        .equals("nav_layout", Value::Null)
        // The default a new install's settings are seeded with
        .equals("content_width", "screen-2xl");

    let layout = json!({
        "groups": {"order": ["library", "providers"], "hidden": ["streaming"]},
        "items": {"library": {"order": ["/series", "/channels"], "hidden": ["/sports-games"]}},
    });
    app.put("/settings/navigation")
        .acting_as(&admin)
        .json(json!({"groups": "library", "items": []}))
        .await
        .assert_invalid(&["groups"]);
    app.put("/settings/navigation")
        .acting_as(&admin)
        .json(layout.clone())
        .await
        .assert_redirect();
    assert_eq!(stored("admin_nav_layout").await?, Some(layout.clone()));
    assert_eq!(stored("admin_nav_active_preset").await?, Some(json!("custom")));

    // Every page shares it, members' too, and General's content width
    setting("content_width", json!("wide"), false).await?;
    app.get("/")
        .acting_as(&member)
        .await
        .assert_inertia()
        .equals("nav_layout.groups.hidden", json!(["streaming"]))
        .equals("nav_layout.items.library.order", json!(["/series", "/channels"]))
        .equals("content_width", "wide");

    app.post("/settings/navigation/reset")
        .acting_as(&member)
        .await
        .assert_forbidden();
    app.post("/settings/navigation/reset")
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(stored("admin_nav_layout").await?, Some(Value::Null));
    assert_eq!(stored("admin_nav_active_preset").await?, Some(json!("default")));
    Ok(())
}

/// Every page shares the images a missing or broken one shows: Settings > Assets'
/// placeholders, stored as a URL, a path on this server or a file on the public disk, else the
/// bundled defaults.
#[laravel::test]
async fn every_page_shares_the_image_placeholders(app: Application) -> laravel::Result<()> {
    let member = user("member@example.com", false).await?;
    setting("logo_placeholder_url", json!(""), false).await?;
    setting("vod_series_poster_placeholder_url", json!(""), false).await?;
    setting("episode_placeholder_url", json!(""), false).await?;
    app.get("/")
        .acting_as(&member)
        .await
        .assert_inertia()
        .equals("placeholders.logo", "/placeholder.png")
        .equals("placeholders.poster", "/vod-series-poster-placeholder.png")
        .equals("placeholders.episode", "/episode-placeholder.png");

    setting("logo_placeholder_url", json!("https://cdn.test/logo.png"), false).await?;
    setting("vod_series_poster_placeholder_url", json!("/custom/poster.png"), false).await?;
    setting(
        "episode_placeholder_url",
        json!("assets/placeholders/episode.png"),
        false,
    )
    .await?;
    app.get("/")
        .acting_as(&member)
        .await
        .assert_inertia()
        .equals("placeholders.logo", "https://cdn.test/logo.png")
        .equals("placeholders.poster", "/custom/poster.png")
        .equals("placeholders.episode", "/storage/assets/placeholders/episode.png");
    Ok(())
}
