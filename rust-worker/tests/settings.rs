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
        .insert(vec![
            Values::new()
                .set("group", "general")
                .set("name", name)
                .set("locked", locked)
                .set("payload", payload),
        ])
        .await?;
    Ok(())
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
        .equals("form.values.show_breadcrumbs", true)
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
    // A locked property keeps its value, and a field the form didn't send isn't written
    assert_eq!(stored("xtream_api_message").await?, Some(json!("locked message")));
    assert_eq!(stored("show_breadcrumbs").await?, None);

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
        .equals("form.values.silence_threshold_db", -50.0)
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
