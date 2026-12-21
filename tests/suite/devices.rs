//! Devices: the Registered Devices registry (admins only) with its logs, sign outs, revokes,
//! restores and deletes, and Device Pairing (every user).

use app::models::User;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str, admin: bool) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", admin)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn device(name: &str, playlist: i64, version: &str, revoked: bool) -> laravel::Result<i64> {
    let mut values = Values::new()
        .set("device_id", format!("device-{name}"))
        .set("device_name", name)
        .set("notifiable_type", "playlist")
        .set("notifiable_id", playlist)
        .set("platform", "androidtv")
        .set("app_version", version)
        .set("last_seen_at", laravel::now())
        .set("created_at", laravel::now())
        .set("updated_at", laravel::now());
    if revoked {
        values = values.set("revoked_at", laravel::now());
    }
    db::table("tv_devices").insert_get_id(values, "id").await
}

#[laravel::test]
async fn registered_devices_are_listed_and_managed(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Living Room List")
                .set("uuid", "00000000-0000-0000-0000-000000000001")
                .set("user_id", bob.id),
            "id",
        )
        .await?;
    let shield = device("Shield", playlist, "1.2.0", false).await?;
    let old = device("Old Box", playlist, "1.0.0", false).await?;
    let blocked = device("Blocked", playlist, "1.2.0", true).await?;
    db::table("tv_device_logs")
        .insert(
            Values::new()
                .set("tv_device_id", shield)
                .set("app_version", "1.2.0")
                .set("size_bytes", 12)
                .set("content", "log line one")
                .set("created_at", "2026-12-01 10:00:00")
                .set("updated_at", "2026-12-01 10:00:00"),
        )
        .await?;

    app.get("/devices/registered").acting_as(&bob).await.assert_forbidden();
    app.get("/devices")
        .acting_as(&admin)
        .await
        .assert_redirect_to("/devices/registered");
    app.get("/devices")
        .acting_as(&bob)
        .await
        .assert_redirect_to("/devices/pairing");

    app.get("/devices/registered")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/Registered")
        .has_count("table.rows", 3)
        .equals("table.rows.0.cells.platform", "Android TV")
        .equals("table.rows.0.cells.playlist", "Living Room List")
        .equals("table.rows.0.cells.owner", "bob@example.com");
    app.get("/devices/registered?search=bob@example")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("table.rows", 3);
    app.get("/devices/registered?revoked=1")
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("table.rows", 1)
        .equals("table.rows.0.cells.device_name", "Blocked")
        .equals("table.rows.0.descriptions.device_name", "Revoked");

    app.get(format!("/devices/registered/{shield}/logs"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/Logs")
        .equals("title", "Logs for Shield")
        .equals("content", "log line one");
    let log: i64 = db::table("tv_device_logs").value("id").await?.or_abort(404)?;
    app.get(format!("/devices/registered/{shield}/logs/{log}/download"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_header("content-type", "text/plain; charset=UTF-8");

    // The old app can't be signed out remotely, and the revoked one is skipped
    app.post("/devices/registered/revoke")
        .acting_as(&admin)
        .json(json!({"keys": [shield.to_string(), old.to_string(), blocked.to_string()]}))
        .await
        .assert_redirect();
    let revoked: Vec<i64> = db::table("tv_devices")
        .filter(col("revoked_at").is_not_null())
        .order_by(col("id").asc())
        .pluck("id")
        .await?;
    assert_eq!(revoked, vec![shield, blocked]);
    app.post(format!("/devices/registered/{shield}/restore"))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(
        db::table("tv_devices")
            .filter(col("revoked_at").is_not_null())
            .count()
            .await?,
        1
    );

    app.delete(format!("/devices/registered/{old}"))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(db::table("tv_devices").count().await?, 2);
    Ok(())
}

#[laravel::test]
async fn a_user_pairs_a_device_with_their_own_auths(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com", false).await?;
    let eve = user("eve@example.com", false).await?;
    let auth = |name: &'static str, owner: i64| async move {
        db::table("playlist_auths")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("username", name)
                    .set("password", "secret")
                    .set("user_id", owner),
                "id",
            )
            .await
    };
    let first = auth("first", bob.id).await?;
    let second = auth("second", bob.id).await?;
    let others = auth("others", eve.id).await?;
    let pairing = |code: &'static str| async move {
        db::table("device_authorizations")
            .insert_get_id(
                Values::new()
                    .set("device_code", format!("device-{code}"))
                    .set("user_code", code)
                    .set("status", "pending")
                    .set("expires_at", "2999-01-01 00:00:00")
                    .set("created_at", laravel::now())
                    .set("updated_at", laravel::now()),
                "id",
            )
            .await
    };
    let id = pairing("XKQP-9F3T").await?;

    app.get("/devices/pairing?code=xkqp9f3t")
        .acting_as(&bob)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/Pairing")
        .equals("form.values.user_code", "XKQP-9F3T");

    // Someone else's credential isn't granted
    app.post("/devices/pairing")
        .acting_as(&bob)
        .json(json!({"user_code": "xkqp9f3t", "playlist_auth_ids": [first.to_string(), others.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("device_authorizations")
            .filter(col("id").eq(id))
            .value::<String>("status")
            .await?
            .as_deref(),
        Some("pending")
    );

    app.post("/devices/pairing")
        .acting_as(&bob)
        .json(json!({"user_code": "xkqp 9f3t", "playlist_auth_ids": [second.to_string(), first.to_string()]}))
        .await
        .assert_redirect_to("/devices/pairing");
    #[derive(db::FromRow)]
    struct Approved {
        status: String,
        playlist_auth_id: Option<i64>,
        approved_by_user_id: Option<i64>,
    }
    let approved: Approved = db::table("device_authorizations")
        .select(["status", "playlist_auth_id", "approved_by_user_id"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.playlist_auth_id, Some(second));
    assert_eq!(approved.approved_by_user_id, Some(bob.id));

    app.post("/devices/pairing")
        .acting_as(&bob)
        .json(json!({"user_code": "NOPE-NOPE", "playlist_auth_ids": [first.to_string()]}))
        .await
        .assert_redirect();
    Ok(())
}

#[laravel::test]
async fn settings_profiles_are_created_edited_and_kept_to_one_default(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let admin = user("admin@example.com", true).await?;
    let bob = user("bob@example.com", false).await?;

    app.get("/devices/profiles").acting_as(&bob).await.assert_forbidden();
    app.get("/devices/profiles/create").acting_as(&admin).await.assert_ok();

    app.post("/devices/profiles")
        .acting_as(&admin)
        .json(json!({"name": ""}))
        .await
        .assert_invalid(&["name"]);

    app.post("/devices/profiles")
        .acting_as(&admin)
        .json(json!({
            "name": "Kids",
            "is_default": true,
            "default_start_page_mode": "enforced",
            "default_start_page_value": "movies",
            "home_screen_style_mode": "default",
            "home_screen_style_value": "not-an-option",
        }))
        .await
        .assert_redirect_to("/devices/profiles");
    let first: i64 = db::table("tv_client_profiles")
        .filter(col("name").eq("Kids"))
        .value("id")
        .await?
        .expect("created");
    let settings: serde_json::Value = db::table("tv_client_profiles")
        .filter(col("id").eq(first))
        .value::<laravel::db::Json<serde_json::Value>>("settings")
        .await?
        .expect("settings")
        .0;
    // An invalid value is dropped, as `TvClientSettings::normalize()` drops it.
    assert_eq!(
        settings,
        json!({"default_start_page": {"mode": "enforced", "value": "movies"}})
    );

    app.get("/devices/profiles")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/Profiles")
        .equals("table.rows.0.cells.name", "Kids")
        .equals("table.rows.0.cells.managed_settings_count", 1);
    app.get(format!("/devices/profiles/{first}/edit"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/ProfileForm")
        .equals("form.values.default_start_page_mode", "enforced")
        .equals("form.values.default_start_page_value", "movies")
        // A collapsible card per group, a setting row each, its value a hidden field beside it
        .equals("form.tabs.0.sections.1.label", "Start and Home")
        .equals("form.tabs.0.sections.1.collapsible", true)
        .equals("form.tabs.0.sections.1.fields.0.name", "default_start_page_mode")
        .equals("form.tabs.0.sections.1.fields.0.input.type", "setting")
        .equals(
            "form.tabs.0.sections.1.fields.0.input.value_field",
            "default_start_page_value",
        )
        .equals("form.tabs.0.sections.1.fields.0.input.default_value", "home")
        .equals("form.tabs.0.sections.1.fields.0.input.modes.1.value", "enforced")
        .equals("form.tabs.0.sections.1.fields.0.note", "App default: Home")
        .equals("form.tabs.0.sections.1.fields.1.name", "default_start_page_value")
        .equals("form.tabs.0.sections.1.fields.1.input.type", "hidden");

    app.post("/devices/profiles")
        .acting_as(&admin)
        .json(json!({"name": "Adults", "is_default": true}))
        .await
        .assert_redirect_to("/devices/profiles");
    let defaults: Vec<String> = db::table("tv_client_profiles")
        .filter(col("is_default").eq(true))
        .pluck("name")
        .await?;
    assert_eq!(defaults, vec!["Adults".to_owned()]);

    app.put(format!("/devices/profiles/{first}"))
        .acting_as(&admin)
        .json(json!({"name": "Kids Room", "default_start_page_mode": ""}))
        .await
        .assert_redirect();
    let renamed: Option<String> = db::table("tv_client_profiles")
        .filter(col("id").eq(first))
        .value("name")
        .await?;
    assert_eq!(renamed.as_deref(), Some("Kids Room"));
    // "Not managed" (the row's empty mode) leaves the setting to the app
    let settings: serde_json::Value = db::table("tv_client_profiles")
        .filter(col("id").eq(first))
        .value::<laravel::db::Json<serde_json::Value>>("settings")
        .await?
        .expect("settings")
        .0;
    assert_eq!(settings, json!({}));

    app.delete(format!("/devices/profiles/{first}"))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(db::table("tv_client_profiles").count().await?, 1);
    Ok(())
}

#[laravel::test]
async fn home_screens_are_laid_out_per_playlist(app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let admin = user("admin@example.com", true).await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Family")
                .set("uuid", "00000000-0000-0000-0000-000000000010")
                .set("user_id", admin.id),
            "id",
        )
        .await?;
    let custom: i64 = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Holiday Picks")
                .set("uuid", "00000000-0000-0000-0000-000000000011")
                .set("user_id", admin.id),
            "id",
        )
        .await?;

    app.get("/devices/home-screens/create")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/HomeScreenForm")
        .has_count("form.values.sections", 7)
        .equals("form.values.sections.0.section", "live_tv")
        .equals("form.values.sections.0.rows.0.kind", "default");

    app.post("/devices/home-screens")
        .acting_as(&admin)
        .json(json!({"name": "Family layout", "mode": "enforced", "target_key": "playlist_id:999"}))
        .await
        .assert_invalid(&["target_key"]);

    let sports_row = |leagues: serde_json::Value, limit: i64| {
        json!([
            {"section": "sports", "nav": true, "home": false, "rows": [
                {"id": "default", "kind": "default"},
                {"kind": "custom", "title": "Football", "leagues": leagues, "range": "next_3_days", "limit": limit,
                 "window_from": "2000-12-15", "window_to": null},
            ]},
            {"section": "live_tv", "nav": false, "home": true, "rows": [{"id": "default", "kind": "default"}]},
        ])
    };
    app.post("/devices/home-screens")
        .acting_as(&admin)
        .json(json!({
            "name": "Family layout",
            "mode": "enforced",
            "target_key": format!("playlist_id:{playlist}"),
            "sections": sports_row(json!([]), 50),
        }))
        .await
        .assert_invalid(&["sections.0.rows.1.window_to"]);
    // The section's own checks run once the declared rules pass
    let mut sections = sports_row(json!([]), 50);
    sections[0]["rows"][1]["window_to"] = json!("2000-01-05");
    app.post("/devices/home-screens")
        .acting_as(&admin)
        .json(json!({
            "name": "Family layout",
            "mode": "enforced",
            "target_key": format!("playlist_id:{playlist}"),
            "sections": sections,
        }))
        .await
        .assert_invalid(&["sections.0.rows.1.leagues", "sections.0.rows.1.limit"]);

    let mut sections = sports_row(json!(["nfl"]), 5);
    sections[0]["rows"][1]["window_to"] = json!("2000-01-05");
    app.post("/devices/home-screens")
        .acting_as(&admin)
        .json(json!({
            "name": "Family layout",
            "mode": "enforced",
            "target_key": format!("playlist_id:{playlist}"),
            "sections": sections,
        }))
        .await
        .assert_redirect();
    #[derive(db::FromRow)]
    struct Saved {
        id: i64,
        playlist_id: Option<i64>,
        mode: Option<String>,
        sections: laravel::db::Json<serde_json::Value>,
    }
    let saved: Saved = db::table("tv_home_screens")
        .select(["id", "playlist_id", "mode", "sections"])
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(saved.playlist_id, Some(playlist));
    assert_eq!(saved.mode.as_deref(), Some("enforced"));
    let layout = saved.sections.0;
    assert_eq!(layout.as_array().map(Vec::len), Some(7));
    assert_eq!(layout[0]["section"], "sports");
    assert_eq!(layout[0]["home"], false);
    assert_eq!(layout[1]["section"], "live_tv");
    assert_eq!(layout[1]["nav"], false);
    let row = &layout[0]["rows"][1];
    assert_eq!(row["kind"], "sports_fixtures");
    assert_eq!(row["title"], "Football");
    assert_eq!(
        row["params"],
        json!({"leagues": ["nfl"], "range": "next_3_days", "limit": 5})
    );
    assert_eq!(row["window"], json!({"from": "12-15", "to": "01-05"}));
    assert!(row["id"].as_str().is_some_and(|id| id.len() == 36));

    app.get("/devices/home-screens")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .component("devices/HomeScreens")
        .equals("table.rows.0.cells.target", "Family")
        .equals("table.rows.0.cells.custom_rows", 1);
    app.get(format!("/devices/home-screens/{}/edit", saved.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.target_key", format!("playlist_id:{playlist}"))
        .equals("form.values.sections.0.rows.1.window_from", "2000-12-15")
        .equals("form.values.sections.0.rows.1.limit", 5);

    // A playlist can only have one
    app.post(format!("/devices/home-screens/{}/duplicate", saved.id))
        .acting_as(&admin)
        .json(json!({"target_key": format!("playlist_id:{playlist}")}))
        .await
        .assert_invalid(&["target_key"]);
    app.post(format!("/devices/home-screens/{}/duplicate", saved.id))
        .acting_as(&admin)
        .json(json!({"target_key": format!("custom_playlist_id:{custom}")}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("tv_home_screens")
            .filter(col("custom_playlist_id").eq(custom))
            .count()
            .await?,
        1
    );

    app.delete(format!("/devices/home-screens/{}", saved.id))
        .acting_as(&admin)
        .await
        .assert_redirect();
    assert_eq!(db::table("tv_home_screens").count().await?, 1);
    Ok(())
}
