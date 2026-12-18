//! Stream File Settings: the list with its counts, filter and Enabled switch, the form (its
//! sync location check, type defaults and media server scan), Copy to User, and the deletes.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str, is_admin: bool, permissions: Value) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", is_admin)
                .set("permissions", permissions)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn setting(owner: &User, name: &str, kind: &str) -> laravel::Result<i64> {
    db::table("stream_file_settings")
        .insert_get_id(
            Values::new()
                .set("user_id", owner.id)
                .set("name", name)
                .set("type", kind)
                .set("location", "/media"),
            "id",
        )
        .await
}

#[derive(db::FromRow)]
struct Saved {
    name: String,
    r#type: String,
    enabled: bool,
    location: Option<String>,
    path_structure: Option<Value>,
    replace_char: String,
    refresh_media_server: bool,
    media_server_integration_id: Option<i64>,
}

async fn saved(id: i64) -> laravel::Result<Saved> {
    db::table("stream_file_settings")
        .select([
            "name",
            "type",
            "enabled",
            "location",
            "path_structure",
            "replace_char",
            "refresh_media_server",
            "media_server_integration_id",
        ])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn users_with_stream_file_sync_list_their_settings(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", false, json!(["use_stream_file_sync"])).await?;
    let bob = user("bob@example.com", false, json!(["use_stream_file_sync"])).await?;
    let carol = user("carol@example.com", false, json!([])).await?;
    let movies = setting(&alice, "Movies", "vod").await?;
    setting(&alice, "Shows", "series").await?;
    setting(&bob, "Theirs", "vod").await?;

    app.get("/stream-file-settings")
        .acting_as(&carol)
        .await
        .assert_forbidden();
    app.get("/stream-file-settings")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("stream-file-settings/Index")
        .equals("table.pagination.total", 2);
    app.get("/stream-file-settings?type=vod")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "Movies")
        .equals("table.rows.0.cells.channels_count", 0);

    app.put(format!("/stream-file-settings/{movies}/flags"))
        .acting_as(&alice)
        .json(json!({"enabled": false}))
        .await
        .assert_redirect();
    assert!(!saved(movies).await?.enabled);

    let theirs = setting(&bob, "Other", "series").await?;
    app.delete(format!("/stream-file-settings/{theirs}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.delete("/stream-file-settings")
        .acting_as(&alice)
        .json(json!({"keys": [movies.to_string(), theirs.to_string()]}))
        .await
        .assert_redirect();
    let left = db::table("stream_file_settings").count().await?;
    assert_eq!(left, 3);
    Ok(())
}

#[laravel::test]
async fn the_form_saves_a_setting(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com", false, json!(["use_stream_file_sync"])).await?;
    let server: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("user_id", alice.id)
                .set("name", "Jellyfin")
                .set("type", "jellyfin")
                .set("auth_method", "api_key"),
            "id",
        )
        .await?;
    let directory = std::env::temp_dir().to_string_lossy().trim_end_matches('/').to_owned();

    app.get("/stream-file-settings/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("stream-file-settings/Edit")
        .equals("form.values.url_type", "proxy")
        .equals("form.values.path_structure", json!(["group", "title"]));

    // The sync location must be a local directory
    app.post("/stream-file-settings")
        .acting_as(&alice)
        .json(json!({"name": "Shows", "type": "series", "enabled": true, "location": "http://example.test"}))
        .await
        .assert_invalid(&["location"]);
    app.post("/stream-file-settings")
        .acting_as(&alice)
        .json(json!({"name": "Shows", "type": "series", "enabled": true, "location": "/no/such/directory"}))
        .await
        .assert_invalid(&["location"]);
    app.post("/stream-file-settings")
        .acting_as(&alice)
        .json(json!({"name": "Shows", "type": "series", "enabled": true}))
        .await
        .assert_invalid(&["location"]);

    app.post("/stream-file-settings")
        .acting_as(&alice)
        .json(json!({
            "name": "Shows",
            "type": "series",
            "enabled": true,
            "location": directory,
            "path_structure": ["series", "season"],
            "replace_char": "dash",
            "refresh_media_server": true,
            "media_server_integration_id": server.to_string(),
            "refresh_delay_seconds": 10,
        }))
        .await
        .assert_redirect();
    let id: i64 = db::table("stream_file_settings")
        .filter(col("name").eq("Shows"))
        .value("id")
        .await?
        .or_abort(404)?;
    let row = saved(id).await?;
    assert_eq!(
        (
            row.r#type.as_str(),
            row.location.as_deref(),
            row.path_structure,
            row.replace_char.as_str(),
            row.refresh_media_server,
            row.media_server_integration_id,
        ),
        (
            "series",
            Some(directory.as_str()),
            Some(json!(["series", "season"])),
            "dash",
            true,
            Some(server),
        )
    );

    // The type stays on edit, and a hidden field keeps its column
    app.put(format!("/stream-file-settings/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "Renamed", "type": "vod", "enabled": false}))
        .await
        .assert_redirect();
    let row = saved(id).await?;
    assert_eq!(
        (
            row.name.as_str(),
            row.r#type.as_str(),
            row.enabled,
            row.location.as_deref()
        ),
        ("Renamed", "series", false, Some(directory.as_str()))
    );

    app.get("/stream-file-settings/preview?type=vod&location=/media&path_structure=group,title&folder_metadata=year&filename_metadata=")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_path("notice", "/media/4K/John Wick Chapter 4 (2023)/John Wick Chapter 4.strm");
    Ok(())
}

#[laravel::test]
async fn admins_copy_a_setting_to_users(app: Application) -> laravel::Result<()> {
    let admin = user("admin@example.com", true, json!([])).await?;
    let alice = user("alice@example.com", false, json!(["use_stream_file_sync"])).await?;
    let mine = setting(&admin, "Shared", "vod").await?;
    let theirs = setting(&alice, "Private", "vod").await?;

    app.post(format!("/stream-file-settings/{theirs}/copy"))
        .acting_as(&alice)
        .json(json!({"user_ids": [admin.id.to_string()]}))
        .await
        .assert_forbidden();
    app.post(format!("/stream-file-settings/{mine}/copy"))
        .acting_as(&admin)
        .from("/stream-file-settings")
        .json(json!({"user_ids": [alice.id.to_string()]}))
        .await
        .assert_redirect_to("/stream-file-settings");
    let copy: i64 = db::table("stream_file_settings")
        .filter(col("user_id").eq(alice.id) & col("name").eq("Shared"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(saved(copy).await?.location.as_deref(), Some("/media"));
    Ok(())
}
