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
