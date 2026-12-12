//! Custom Playlists: the list with its counts and the pooled-sources proxy lock, the create and
//! edit form with its Processing tab, its groups and categories, and the delete.

use app::models::User;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", false)
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn custom_playlist(owner: &User, name: &str) -> laravel::Result<(i64, String)> {
    let uuid = laravel::str::uuid().to_string();
    let id = db::table("custom_playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", uuid.clone())
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    Ok((id, uuid))
}

#[laravel::test]
async fn a_custom_playlist_is_created_edited_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;

    app.get("/custom-playlists/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("custom-playlists/Edit")
        .equals("form.values.streams", 1);
    app.post("/custom-playlists")
        .acting_as(&alice)
        .json(json!({
            "name": "Favorites",
            "user_agent": "VLC",
            "hdhr_enabled": true,
            "m3u_enabled": true,
            "xapi_enabled": true,
            "xmltv_enabled": true,
            "streams": 1,
            "available_streams": 0,
            "id_channel_by": "stream_id",
        }))
        .await
        .assert_redirect();
    let id: i64 = db::table("custom_playlists")
        .filter(col("user_id").eq(alice.id))
        .value("id")
        .await?
        .or_abort(404)?;

    app.get(format!("/custom-playlists/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/custom-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.name", "Favorites")
        .equals("table.active_tab", "groups")
        .equals("table.pagination.total", 0);

    // The Processing tab keeps only each action's own keys
    app.put(format!("/custom-playlists/{id}"))
        .acting_as(&alice)
        .json(json!({
            "name": "Favs",
            "processing_config": [
                {"enabled": true, "action": "sort_alpha", "type": "live", "groups": ["all"], "column": "name", "sort": "DESC", "start": 5},
                {"enabled": false, "action": "recount", "type": "all", "groups": ["all"], "column": "title", "sort": "ASC", "start": 100},
            ],
        }))
        .await
        .assert_redirect();
    let (name, config): (String, Option<Value>) = db::table("custom_playlists")
        .select(["name", "processing_config"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(name, "Favs");
    assert_eq!(
        config,
        Some(json!([
            {"enabled": true, "action": "sort_alpha", "type": "live", "groups": ["all"], "column": "name", "sort": "DESC"},
            {"enabled": false, "action": "recount", "type": "all", "groups": ["all"], "start": 100},
        ]))
    );
    app.put(format!("/custom-playlists/{id}"))
        .acting_as(&alice)
        .json(json!({"processing_config": [{"action": "shuffle", "type": "all"}]}))
        .await
        .assert_invalid(&["processing_config.0.action"]);

    app.delete(format!("/custom-playlists/{id}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/custom-playlists");
    assert_eq!(db::table("custom_playlists").filter(col("id").eq(id)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn groups_and_categories_are_created_renamed_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let (id, uuid) = custom_playlist(&alice, "Mine").await?;
    let (other, _) = custom_playlist(&alice, "Other").await?;

    app.post(format!("/custom-playlists/{id}/tags/groups"))
        .acting_as(&alice)
        .json(json!({"name": "Sports"}))
        .await
        .assert_redirect();
    app.post(format!("/custom-playlists/{id}/tags/categories"))
        .acting_as(&alice)
        .json(json!({"name": "Dramas"}))
        .await
        .assert_redirect();
    app.post(format!("/custom-playlists/{id}/tags/groups"))
        .acting_as(&bob)
        .json(json!({"name": "Theirs"}))
        .await
        .assert_not_found();

    let group: i64 = db::table("tags")
        .filter(col("type").eq(uuid.as_str()))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(
        db::table("tags")
            .filter(col("type").eq(format!("{uuid}-category")))
            .count()
            .await?,
        1
    );
    app.get(format!("/custom-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.tabs.0.badge", 1)
        .equals("table.tabs.1.badge", 1)
        .equals("table.rows.0.cells.name", "Sports");

    app.put(format!("/custom-playlists/{id}/tags/groups/{group}"))
        .acting_as(&alice)
        .json(json!({"name": "Live Sports"}))
        .await
        .assert_redirect();
    app.get(format!("/custom-playlists/{id}/edit?activeTab=groups"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.name", "Live Sports");
    // The Processing tab offers the playlist's groups
    app.get(format!("/custom-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("form.tabs.2.name", "processing");

    // Another playlist's tag is out of reach
    app.delete(format!("/custom-playlists/{other}/tags/groups/{group}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.delete(format!("/custom-playlists/{id}/tags/groups/{group}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(db::table("tags").filter(col("id").eq(group)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn pooled_sources_hold_the_proxy_on(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (id, _) = custom_playlist(&alice, "Pooled").await?;
    let source = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id)
                .set("profiles_enabled", true)
                .set("profiles_redirect", false),
            "id",
        )
        .await?;
    let channel = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("title", "News")
                .set("playlist_id", source)
                .set("user_id", alice.id)
                .set("is_vod", false)
                .set("enabled", true),
            "id",
        )
        .await?;
    db::table("channel_custom_playlist")
        .insert(Values::new().set("channel_id", channel).set("custom_playlist_id", id))
        .await?;

    app.get("/custom-playlists")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("custom-playlists/Index")
        .equals("table.rows.0.cells.live_channels_count", 1)
        .equals("table.rows.0.cells.enable_proxy", true);
    // Switched on quietly as the list draws it
    let proxy: bool = db::table("custom_playlists")
        .filter(col("id").eq(id))
        .value("enable_proxy")
        .await?
        .or_abort(404)?;
    assert!(proxy);
    Ok(())
}
