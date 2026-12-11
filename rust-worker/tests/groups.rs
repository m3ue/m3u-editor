//! Groups and VOD Groups: the playlist tabs, the counts, the inline cells and switch, new and
//! merged groups, and the actions on a group's channels.

use app::jobs::FindAndReplace;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "playlists",
        values
            .set("name", name)
            .set("uuid", laravel::str::uuid())
            .set("user_id", user.id),
    )
    .await
}

async fn group(user: &User, playlist: i64, name: &str, values: Values) -> laravel::Result<i64> {
    insert(
        "groups",
        values
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", user.id)
            .set("playlist_id", playlist),
    )
    .await
}

async fn channel(user: &User, playlist: i64, group: i64, enabled: bool, vod: bool) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("name", "Channel")
            .set("title", "Channel")
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("group_id", group)
            .set("enabled", enabled)
            .set("is_vod", vod),
    )
    .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    db::table(table)
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn lists_a_playlists_groups_with_their_counts(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = playlist(&alice, "A Provider", Values::new().set("auto_sort_groups", true)).await?;
    let second = playlist(&alice, "B Provider", Values::new().set("enable_channels", true)).await?;
    let news = group(
        &alice,
        first,
        "News",
        Values::new().set("type", "live").set("sort_order", 1),
    )
    .await?;
    let merged = group(
        &alice,
        first,
        "All News",
        Values::new()
            .set("type", "live")
            .set("is_merged", true)
            .set("custom", true)
            .set("sort_order", 2),
    )
    .await?;
    let local = group(
        &alice,
        first,
        "Local",
        Values::new()
            .set("type", "live")
            .set("parent_id", merged)
            .set("sort_order", 3),
    )
    .await?;
    group(&alice, first, "Movies", Values::new().set("type", "vod")).await?;
    group(&alice, second, "Sports", Values::new().set("type", "live")).await?;
    let theirs = playlist(&bob, "Bob's", Values::new()).await?;
    group(&bob, theirs, "Theirs", Values::new().set("type", "live")).await?;
    channel(&alice, first, news, true, false).await?;
    channel(&alice, first, news, false, false).await?;
    channel(&alice, first, local, true, false).await?;

    app.get("/groups")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("groups/Index")
        .equals("table.tabs.0.label", "A Provider")
        .equals("table.tabs.0.badge", 3)
        .equals("table.tabs.1.badge", 1)
        .equals("table.active_tab", first.to_string())
        .equals("table.pagination.total", 3)
        .equals("table.rows.0.key", news.to_string())
        .equals("table.rows.0.cells.live_channels_count", 2)
        .equals("table.rows.0.descriptions.live_channels_count", "Enabled: 1")
        // Group Auto Sort keeps a provider group's order; a custom one stays editable
        .equals("table.rows.0.disabled", json!(["sort_order"]))
        .equals("table.rows.0.actions", json!(["actions", "edit"]))
        .equals("table.rows.1.cells.live_channels_count", 1)
        .equals("table.rows.1.cells.children_count", 1)
        .equals("table.rows.1.actions", json!(["actions", "edit", "delete"]))
        .equals("table.rows.2.cells.parent", "All News");

    // "Enable new Live channels" locks the switch on
    app.get(format!("/groups?activeTab={second}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.enabled", true)
        .equals("table.rows.0.disabled", json!(["enabled"]));

    app.get("/groups?search=news&is_merged=1")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", merged.to_string());

    app.get("/vod-groups")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("vod-groups/Index")
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.name", "Movies");
    Ok(())
}

#[laravel::test]
async fn creating_and_editing_groups(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new().set("auto_sort_groups", true)).await?;

    app.post("/groups")
        .acting_as(&alice)
        .json(json!({"name": "Favorites", "enabled": true, "playlist_id": provider.to_string(), "sort_order": 5}))
        .await
        .assert_redirect();
    let custom: i64 = db::table("groups")
        .filter(col("name").eq("Favorites"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert!(column::<bool>("groups", custom, "custom").await?);
    assert_eq!(column::<String>("groups", custom, "type").await?, "live");

    app.post("/vod-groups/merged")
        .acting_as(&alice)
        .json(json!({"name": "All Movies", "playlist_id": provider.to_string()}))
        .await
        .assert_redirect();
    let merged: i64 = db::table("groups")
        .filter(col("name").eq("All Movies"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert!(column::<bool>("groups", merged, "is_merged").await?);
    assert_eq!(column::<String>("groups", merged, "name_internal").await?, "All Movies");

    // A cleared name goes back to the provider's; a provider group's order is locked
    let news = group(&alice, provider, "News", Values::new().set("type", "live")).await?;
    app.put(format!("/groups/{news}/cells"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"name": "Headlines"}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<String>("groups", news, "name").await?, "Headlines");
    app.put(format!("/groups/{news}/cells"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"name": ""}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<String>("groups", news, "name").await?, "News");
    app.put(format!("/groups/{news}/cells"))
        .acting_as(&alice)
        .json(json!({"sort_order": "3"}))
        .await
        .assert_forbidden();
    app.put(format!("/groups/{custom}/cells"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"sort_order": "3"}))
        .await
        .assert_redirect_to("/groups");

    app.put(format!("/groups/{news}/flags"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"enabled": true}))
        .await
        .assert_redirect_to("/groups");
    assert!(column::<bool>("groups", news, "enabled").await?);

    // Only custom groups delete, and never as the other kind's
    app.delete(format!("/groups/{news}"))
        .acting_as(&alice)
        .await
        .assert_forbidden();
    app.delete(format!("/vod-groups/{custom}"))
        .acting_as(&alice)
        .await
        .assert_not_found();
    app.delete(format!("/groups/{custom}"))
        .acting_as(&alice)
        .from("/groups")
        .await
        .assert_redirect_to("/groups");
    assert!(!db::table("groups").filter(col("id").eq(custom)).exists().await?);
    Ok(())
}

#[laravel::test]
async fn acting_on_a_groups_channels(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<FindAndReplace>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let news = group(&alice, provider, "News", Values::new().set("type", "live")).await?;
    let sports = group(&alice, provider, "Sports", Values::new().set("type", "live")).await?;
    let elsewhere = group(&alice, other, "Elsewhere", Values::new().set("type", "live")).await?;
    let first = channel(&alice, provider, news, false, false).await?;
    let second = channel(&alice, provider, news, false, false).await?;
    let profile = insert(
        "stream_profiles",
        Values::new().set("name", "Transcode").set("user_id", alice.id),
    )
    .await?;

    // The move targets: the group's playlist's groups, else every playlist's
    let targets = app.get(format!("/groups/{news}/move-targets")).acting_as(&alice).await;
    assert_eq!(targets.json().as_array().map(Vec::len), Some(2));
    let targets = app.get("/groups/move-targets?search=else").acting_as(&alice).await;
    assert_eq!(targets.json()[0]["label"], json!("Elsewhere (Other)"));

    app.post(format!("/groups/{news}/enable-channels"))
        .acting_as(&alice)
        .from("/groups")
        .await
        .assert_redirect_to("/groups");
    assert!(column::<bool>("channels", first, "enabled").await?);

    app.post(format!("/groups/{news}/stream-profile"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"stream_profile_id": profile.to_string(), "apply_to_new_channels": true}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<i64>("channels", second, "stream_profile_id").await?, profile);
    assert_eq!(column::<i64>("groups", news, "stream_profile_id").await?, profile);

    app.post(format!("/groups/{news}/recount"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"start": 100}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<i32>("channels", first, "channel").await?, 100);
    assert_eq!(column::<i32>("channels", second, "channel").await?, 101);

    // A group of another playlist is skipped
    app.post("/groups/move")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [news.to_string(), elsewhere.to_string()], "group": [sports.to_string()]}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<i64>("channels", first, "group_id").await?, sports);
    assert_eq!(column::<String>("channels", first, "group").await?, "Sports");

    app.post("/groups/disable")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [sports.to_string()]}))
        .await
        .assert_redirect_to("/groups");
    assert!(!column::<bool>("groups", sports, "enabled").await?);

    // Find & Replace: the selection, else a playlist's groups of the kind
    app.post("/groups/find-replace")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [news.to_string()], "use_regex": false, "find_replace": "News", "replace_with": "Headlines"}))
        .await
        .assert_redirect_to("/groups");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.target == "groups"
            && job.options.scope.ids == Some(vec![news])
            && job.context["job"] == "App\\Jobs\\GroupFindAndReplace"
    });
    app.post("/vod-groups/find-replace-reset")
        .acting_as(&alice)
        .from("/vod-groups")
        .json(json!({"all_playlists": false, "playlist": other.to_string()}))
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_pushed_where::<FindAndReplace>(|job| {
        job.options.reset
            && job.options.scope.playlist_id == Some(other)
            && job.options.scope.group_type.as_deref() == Some("vod")
    });
    Ok(())
}
