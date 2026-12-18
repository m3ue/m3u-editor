//! Easy Editor: the playlist's groups, the picked group's channels, both panes' drag sort, a
//! channel dropped on another group, New Group and Renumber all groups.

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

async fn group(user: &User, playlist: i64, name: &str, sort_order: i64, custom: bool) -> laravel::Result<i64> {
    insert(
        "groups",
        Values::new()
            .set("name", name)
            .set("name_internal", name)
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("type", "live")
            .set("sort_order", sort_order)
            .set("custom", custom),
    )
    .await
}

async fn channel(user: &User, playlist: i64, group: i64, title: &str, sort: i64) -> laravel::Result<i64> {
    insert(
        "channels",
        Values::new()
            .set("name", title)
            .set("title", title)
            .set("user_id", user.id)
            .set("playlist_id", playlist)
            .set("group_id", group)
            .set("group", "News")
            .set("enabled", true)
            .set("is_vod", false)
            .set("sort", sort),
    )
    .await
}

async fn number(table: &str, id: i64, column: &str) -> laravel::Result<f64> {
    let query = db::table(table).filter(col("id").eq(id));
    Ok(if column == "channel" {
        query
            .value::<Option<i32>>(column)
            .await?
            .flatten()
            .map_or(-1.0, f64::from)
    } else {
        query
            .value::<Option<laravel::numeric::Decimal>>(column)
            .await?
            .flatten()
            .and_then(|value| value.to_string().parse().ok())
            .unwrap_or(-1.0)
    })
}

#[laravel::test]
async fn groups_and_channels_are_edited_and_sorted(app: Application) -> laravel::Result<()> {
    let bob = user("bob@example.com").await?;
    let response = app.get("/easy-editor").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.component("easy-editor/Index")
        .equals("playlist_id", json!(null))
        .equals("groups", json!(null));

    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid())
            .set("user_id", bob.id),
    )
    .await?;
    let news = group(&bob, playlist, "News", 1, false).await?;
    let sports = group(&bob, playlist, "Sports", 2, true).await?;
    let first = channel(&bob, playlist, news, "First", 0).await?;
    let second = channel(&bob, playlist, news, "Second", 0).await?;
    let third = channel(&bob, playlist, news, "Third", 0).await?;

    // The first playlist, its groups, no group picked
    let response = app.get("/easy-editor").acting_as(&bob).await;
    let page = response.assert_ok().assert_inertia();
    page.component("easy-editor/Index")
        .equals("playlist_id", playlist)
        .equals("content_type", "live")
        .equals("groups.rows.0.cells.name", "News")
        .equals("groups.rows.0.cells.channels_count", 3)
        .equals("groups.rows.1.cells.custom", "1")
        .equals("channels", json!(null));

    // A group picked: its channels
    let response = app
        .get(format!(
            "/easy-editor?playlistId={playlist}&contentType=live&group={news}"
        ))
        .acting_as(&bob)
        .await;
    let page = response.assert_ok().assert_inertia();
    page.component("easy-editor/Index")
        .equals("selected_group", news)
        .equals("group_name", "News");
    assert_eq!(page.page().props["channels"]["rows"].as_array().map(Vec::len), Some(3));

    // Groups dragged: Sports first
    app.post("/easy-editor/groups/reorder")
        .acting_as(&bob)
        .json(json!({"order": [sports.to_string(), news.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(number("groups", sports, "sort_order").await?, 1.0);
    assert_eq!(number("groups", news, "sort_order").await?, 2.0);

    // Channels that shared one sort value get a sequence, the dragged order kept
    app.post("/easy-editor/channels/reorder")
        .acting_as(&bob)
        .json(json!({"order": [third.to_string(), first.to_string(), second.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(number("channels", third, "sort").await?, 1.0);
    assert_eq!(number("channels", first, "sort").await?, 2.0);
    assert_eq!(number("channels", second, "sort").await?, 3.0);

    // Someone else's reorder is refused
    let eve = user("eve@example.com").await?;
    app.post("/easy-editor/groups/reorder")
        .acting_as(&eve)
        .json(json!({"order": [news.to_string()]}))
        .await
        .assert_not_found();

    // A channel dropped on Sports
    app.post(format!("/easy-editor/groups/{sports}/move"))
        .acting_as(&bob)
        .json(json!({"key": first.to_string()}))
        .await
        .assert_redirect();
    let moved: Option<i64> = db::table("channels")
        .filter(col("id").eq(first))
        .value("group_id")
        .await?
        .flatten();
    assert_eq!(moved, Some(sports));
    let name: Option<String> = db::table("channels")
        .filter(col("id").eq(first))
        .value("group")
        .await?
        .flatten();
    assert_eq!(name.as_deref(), Some("Sports"));

    // New Group goes last
    app.post(format!("/easy-editor/groups?playlistId={playlist}&contentType=live"))
        .acting_as(&bob)
        .json(json!({"name": "Kids"}))
        .await
        .assert_redirect();
    let kids: i64 = db::table("groups")
        .filter(col("name").eq("Kids"))
        .value("id")
        .await?
        .or_abort(404)?;
    assert_eq!(number("groups", kids, "sort_order").await?, 3.0);

    // Renumber all groups: Sports' channel, then News' in their sort order
    app.post(format!(
        "/easy-editor/groups/renumber?playlistId={playlist}&contentType=live"
    ))
    .acting_as(&bob)
    .json(json!({"start": 100, "active_only": false}))
    .await
    .assert_redirect();
    assert_eq!(number("channels", first, "channel").await?, 100.0);
    assert_eq!(number("channels", third, "channel").await?, 101.0);
    assert_eq!(number("channels", second, "channel").await?, 102.0);
    Ok(())
}
