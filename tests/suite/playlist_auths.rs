//! Playlist Auths: the list, the create and edit form with its uniqueness checks and playlist
//! assignment, the Enabled switch and the deletes.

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

async fn playlist(table: &str, owner: &User, name: &str) -> laravel::Result<i64> {
    db::table(table)
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn assignment(auth: i64) -> laravel::Result<Option<(String, i64)>> {
    db::table("authenticatables")
        .select(["authenticatable_type", "authenticatable_id"])
        .filter(col("playlist_auth_id").eq(auth))
        .first()
        .await
}

#[laravel::test]
async fn a_playlist_auth_is_created_edited_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let source = playlist("playlists", &alice, "Provider").await?;
    let custom = playlist("custom_playlists", &alice, "Favorites").await?;
    let theirs = playlist("playlists", &bob, "Theirs").await?;

    app.get("/playlist-auths/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlist-auths/Edit")
        .equals("form.values.enabled", true)
        .equals("form.values.proxy_profile_access", "all");

    // A username in a stream URL can't have a slash, and someone else's playlist isn't offered
    app.post("/playlist-auths")
        .acting_as(&alice)
        .json(json!({"name": "Living room", "username": "living/room", "password": "secret"}))
        .await
        .assert_invalid(&["username"]);
    app.post("/playlist-auths")
        .acting_as(&alice)
        .json(json!({"name": "Living room", "username": "living", "password": "secret", "assigned_playlist": format!("playlist|{theirs}")}))
        .await
        .assert_invalid(&["assigned_playlist"]);

    app.post("/playlist-auths")
        .acting_as(&alice)
        .json(json!({
            "name": "Living room",
            "enabled": true,
            "username": "living",
            "password": "secret",
            "expires_at": "2030-01-02T03:04",
            "max_connections": 2,
            "assigned_playlist": format!("playlist|{source}"),
        }))
        .await
        .assert_redirect_to("/playlist-auths");
    let auth: i64 = db::table("playlist_auths")
        .filter(col("username").eq("living"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(assignment(auth).await?, Some(("playlist".to_owned(), source)));

    // Usernames are unique across auths and aliases
    app.post("/playlist-auths")
        .acting_as(&bob)
        .json(json!({"name": "Copy", "username": "living", "password": "secret"}))
        .await
        .assert_invalid(&["username"]);

    app.get("/playlist-auths")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("playlist-auths/Index")
        .equals("table.rows.0.cells.name", "Living room")
        .equals("table.rows.0.cells.assigned_model_name", "Provider")
        .equals("table.rows.0.cells.storage_used_bytes", "N/A");
    app.get("/playlist-auths")
        .acting_as(&bob)
        .await
        .assert_inertia()
        .has_count("table.rows", 0);
    app.get(format!("/playlist-auths/{auth}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();

    app.get(format!("/playlist-auths/{auth}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.expires_at", "2030-01-02T03:04")
        .equals("form.values.max_connections", 2)
        .equals("form.values.assigned_playlist", format!("playlist|{source}"));

    // Moving it to the custom playlist, with DVR on
    app.put(format!("/playlist-auths/{auth}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Den",
            "username": "living",
            "password": "secret",
            "expires_at": "",
            "dvr_enabled": true,
            "dvr_storage_quota_gb": 5,
            "assigned_playlist": format!("custom_playlist|{custom}"),
        }))
        .await
        .assert_redirect();
    let (name, expires, quota): (String, Option<laravel::time::Timestamp>, Option<i32>) = db::table("playlist_auths")
        .select(["name", "expires_at", "dvr_storage_quota_gb"])
        .filter(col("id").eq(auth))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((name.as_str(), expires, quota), ("Den", None, Some(5)));
    assert_eq!(assignment(auth).await?, Some(("custom_playlist".to_owned(), custom)));
    app.get("/playlist-auths")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.storage_used_bytes", "N/A / 5 GB");

    // A second auth isn't offered the custom playlist the first one has
    app.get("/playlist-auths/create")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .has_count("form.tabs.0.sections.0.fields.7.input.options", 1);

    // Clearing the assignment, then the Enabled switch
    app.put(format!("/playlist-auths/{auth}"))
        .acting_as(&alice)
        .json(json!({"name": "Den", "username": "living", "password": "secret", "assigned_playlist": null}))
        .await
        .assert_redirect();
    assert_eq!(assignment(auth).await?, None);
    app.put(format!("/playlist-auths/{auth}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    let enabled: Option<bool> = db::table("playlist_auths")
        .filter(col("id").eq(auth))
        .value("enabled")
        .await?;
    assert_eq!(enabled, Some(false));

    app.delete(format!("/playlist-auths/{auth}"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.delete("/playlist-auths")
        .acting_as(&alice)
        .json(json!({"keys": [auth.to_string()]}))
        .await
        .assert_redirect();
    assert!(!db::table("playlist_auths").filter(col("id").eq(auth)).exists().await?);
    Ok(())
}
