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
        .equals("table.active_tab", "live")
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
    app.get(format!("/custom-playlists/{id}/edit?activeTab=groups"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.tabs.3.badge", 1)
        .equals("table.tabs.4.badge", 1)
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
        .equals("table.rows.0.cells.enable_proxy", true)
        .equals("table.rows.0.actions.7", "edit")
        .equals("table.rows.0.actions.8", "view");
    // Switched on quietly as the list draws it
    let proxy: bool = db::table("custom_playlists")
        .filter(col("id").eq(id))
        .value("enable_proxy")
        .await?
        .or_abort(404)?;
    assert!(proxy);
    Ok(())
}

async fn live_channel(owner: &User, title: &str, is_vod: bool) -> laravel::Result<i64> {
    db::table("channels")
        .insert_get_id(
            Values::new()
                .set("name", title)
                .set("title", title)
                .set("user_id", owner.id)
                .set("is_vod", is_vod)
                .set("enabled", true),
            "id",
        )
        .await
}

#[laravel::test]
async fn channels_are_attached_numbered_grouped_and_detached(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let (id, uuid) = custom_playlist(&alice, "Mine").await?;
    let news = live_channel(&alice, "News", false).await?;
    let sports = live_channel(&alice, "Sports", false).await?;
    let movie = live_channel(&alice, "Movie", true).await?;
    let theirs = live_channel(&bob, "Theirs", false).await?;

    // Only the user's channels of the relation's kind, not yet attached
    app.get(format!("/custom-playlists/{id}/items/live/attach-options?search=s"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_json_count(2);
    app.post(format!("/custom-playlists/{id}/items/live/attach"))
        .acting_as(&alice)
        .json(json!({"record_ids": [news.to_string(), sports.to_string(), movie.to_string(), theirs.to_string()]}))
        .await
        .assert_redirect();
    let attached: Vec<i64> = db::table("channel_custom_playlist")
        .filter(col("custom_playlist_id").eq(id))
        .order_by(col("channel_id").asc())
        .pluck("channel_id")
        .await?;
    assert_eq!(attached, vec![news, sports]);
    app.get(format!("/custom-playlists/{id}/items/live/attach-options?search=s"))
        .acting_as(&alice)
        .await
        .assert_json_count(0);

    // The pivot's channel number, a sub-channel, and sort order
    app.put(format!("/custom-playlists/{id}/items/live/{news}/pivot"))
        .acting_as(&alice)
        .json(json!({"channel": "5.1", "sort": "2"}))
        .await
        .assert_redirect();
    app.put(format!("/custom-playlists/{id}/items/live/{news}/pivot"))
        .acting_as(&alice)
        .json(json!({"channel": "five"}))
        .await
        .assert_invalid(&["channel"]);
    app.put(format!("/custom-playlists/{id}/items/live/{theirs}/pivot"))
        .acting_as(&alice)
        .json(json!({"sort": "1"}))
        .await
        .assert_not_found();
    let (number, minor): (Option<i32>, Option<i16>) = db::table("channel_custom_playlist")
        .select(["channel_number", "channel_minor"])
        .filter(col("custom_playlist_id").eq(id) & col("channel_id").eq(news))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((number, minor), (Some(5), Some(1)));

    // A group of the playlist's, on one channel
    app.post(format!("/custom-playlists/{id}/tags/groups"))
        .acting_as(&alice)
        .json(json!({"name": "Headlines"}))
        .await
        .assert_redirect();
    let tag: i64 = db::table("tags")
        .filter(col("type").eq(uuid.as_str()))
        .value("id")
        .await?
        .or_abort(404)?;
    db::table("taggables")
        .insert(
            Values::new()
                .set("tag_id", tag)
                .set("taggable_type", "App\\Models\\Channel")
                .set("taggable_id", news),
        )
        .await?;

    app.get(format!(
        "/custom-playlists/{id}/edit?activeTab=live&sort=channel&direction=asc"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_inertia()
    .equals("table.active_tab", "live")
    .equals("table.tabs.0.badge", 2)
    .equals("table.pagination.total", 2)
    .equals("table.rows.0.cells.channel", "5.1")
    .equals("table.rows.0.cells.custom_group.0", "Headlines");
    app.get(format!(
        "/custom-playlists/{id}/edit?activeTab=live&custom_group=Headlines"
    ))
    .acting_as(&alice)
    .await
    .assert_inertia()
    .equals("table.pagination.total", 1)
    .equals("table.rows.0.cells.info", "News");
    app.get(format!(
        "/custom-playlists/{id}/edit?activeTab=live&custom_group=__uncategorized"
    ))
    .acting_as(&alice)
    .await
    .assert_inertia()
    .equals("table.pagination.total", 1)
    .equals("table.rows.0.cells.info", "Sports");
    app.get(format!("/custom-playlists/{id}/edit?activeTab=live&search=headl"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1);

    // Renumbered inside the playlist only
    app.post(format!("/custom-playlists/{id}/items/live/recount"))
        .acting_as(&alice)
        .json(json!({"keys": [news.to_string(), sports.to_string()], "start": 100}))
        .await
        .assert_redirect();
    let numbers: Vec<Option<i32>> = db::table("channel_custom_playlist")
        .filter(col("custom_playlist_id").eq(id))
        .order_by(col("channel_id").asc())
        .pluck("channel_number")
        .await?;
    assert!(numbers.iter().all(|number| number.is_some_and(|number| number >= 100)));
    let own: Option<i32> = db::table("channels")
        .filter(col("id").eq(news))
        .value("channel")
        .await?
        .flatten();
    assert_eq!(own, None);

    // Detached, and off the playlist's groups
    app.delete(format!("/custom-playlists/{id}/items/live/{news}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(
        db::table("channel_custom_playlist")
            .filter(col("custom_playlist_id").eq(id))
            .pluck::<i64>("channel_id")
            .await?,
        vec![sports]
    );
    assert_eq!(
        db::table("taggables")
            .filter(
                col("taggable_type").eq("App\\Models\\Channel") & col("taggable_id").eq(news) & col("tag_id").eq(tag)
            )
            .count()
            .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn series_are_attached_sorted_and_detached(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (id, _) = custom_playlist(&alice, "Mine").await?;
    let source = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let series = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Drama Show")
                .set("import_batch_no", "manual")
                .set("playlist_id", source)
                .set("user_id", alice.id)
                .set("enabled", true),
            "id",
        )
        .await?;

    app.get(format!(
        "/custom-playlists/{id}/items/series/attach-options?search=drama"
    ))
    .acting_as(&alice)
    .await
    .assert_ok()
    .assert_json_count(1);
    app.post(format!("/custom-playlists/{id}/items/series/attach"))
        .acting_as(&alice)
        .json(json!({"record_ids": [series.to_string()]}))
        .await
        .assert_redirect();
    app.put(format!("/custom-playlists/{id}/items/series/{series}/pivot"))
        .acting_as(&alice)
        .json(json!({"sort": "3"}))
        .await
        .assert_redirect();
    app.get(format!("/custom-playlists/{id}/edit?activeTab=series"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("table.active_tab", "series")
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.cells.sort", "3");
    // Renumbering is the channels' only
    app.post(format!("/custom-playlists/{id}/items/series/recount"))
        .acting_as(&alice)
        .json(json!({"keys": [series.to_string()], "start": 1}))
        .await
        .assert_not_found();

    app.delete(format!("/custom-playlists/{id}/items/series/{series}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    assert_eq!(
        db::table("series_custom_playlist")
            .filter(col("custom_playlist_id").eq(id))
            .count()
            .await?,
        0
    );
    Ok(())
}

#[laravel::test]
async fn the_create_buttons_open_their_forms_with_the_playlist_picked(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (id, _) = custom_playlist(&alice, "Favorites").await?;

    for (tab, url, title) in [
        (
            "live",
            format!("/channels/create?custom_playlist={id}"),
            "New Custom Channel",
        ),
        ("vod", format!("/vods/create?custom_playlist={id}"), "New Custom VOD"),
    ] {
        app.get(format!("/custom-playlists/{id}/edit?activeTab={tab}"))
            .acting_as(&alice)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("table.header_actions.0.name", "create")
            .equals("table.header_actions.0.url", url.as_str())
            // In a sheet over the playlist, as the old panel's slide-over
            .equals("table.header_actions.0.slide_over", true);
        app.get(url)
            .acting_as(&alice)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("title", title)
            .equals("form.values.custom_playlist_id", id.to_string());
    }
    Ok(())
}

/// A channel in the playlist, with its own sort order and the pivot's.
async fn attached_channel(
    owner: &User,
    playlist: i64,
    title: &str,
    is_vod: bool,
    own: f64,
    pivot: Option<f64>,
) -> laravel::Result<i64> {
    let channel = live_channel(owner, title, is_vod).await?;
    db::table("channels")
        .filter(col("id").eq(channel))
        .update(Values::new().set("sort", own))
        .await?;
    db::table("channel_custom_playlist")
        .insert(
            Values::new()
                .set("channel_id", channel)
                .set("custom_playlist_id", playlist)
                .set("sort", pivot),
        )
        .await?;
    Ok(channel)
}

/// An item's pivot sort order in the playlist.
async fn pivot_sort(table: &str, key: &str, playlist: i64, item: i64) -> laravel::Result<Option<f64>> {
    let rows = db::table(table)
        .select([col(key).alias("id"), db::raw!("sort::float8").alias("sort")])
        .filter(col("custom_playlist_id").eq(playlist))
        .filter(col(key).eq(item))
        .get::<(i64, Option<f64>)>()
        .await?;
    Ok(rows.first().and_then(|(_, sort)| *sort))
}

#[laravel::test]
async fn items_groups_and_categories_are_dragged_into_a_new_order(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (id, uuid) = custom_playlist(&alice, "Mine").await?;

    // Ordered by the pivot's sort, else the channel's own: first (2), second (5), third (9)
    let first = attached_channel(&alice, id, "First", false, 1.0, Some(2.0)).await?;
    let second = attached_channel(&alice, id, "Second", false, 5.0, None).await?;
    let third = attached_channel(&alice, id, "Third", false, 1.0, Some(9.0)).await?;
    let film = attached_channel(&alice, id, "Film", true, 1.0, Some(3.0)).await?;
    app.get(format!("/custom-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("reorder", format!("/custom-playlists/{id}/items/live/reorder"));
    // The page held first and third, dragged to third, first: the pivot changes, the channels don't
    app.post(format!("/custom-playlists/{id}/items/live/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [third.to_string(), first.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        pivot_sort("channel_custom_playlist", "channel_id", id, third).await?,
        Some(2.0)
    );
    assert_eq!(
        pivot_sort("channel_custom_playlist", "channel_id", id, second).await?,
        None
    );
    assert_eq!(
        pivot_sort("channel_custom_playlist", "channel_id", id, first).await?,
        Some(9.0)
    );
    assert_eq!(
        pivot_sort("channel_custom_playlist", "channel_id", id, film).await?,
        Some(3.0)
    );
    let own: Option<laravel::numeric::Decimal> = db::table("channels")
        .filter(col("id").eq(third))
        .value("sort")
        .await?
        .flatten();
    assert_eq!(
        own.map(|sort| sort.to_string().parse::<f64>().unwrap_or(-1.0)),
        Some(1.0)
    );

    // Series
    let source = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let mut shows = Vec::new();
    for (name, sort) in [("Pilot", 1.0), ("Finale", 2.0)] {
        let show = db::table("series")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("import_batch_no", "manual")
                    .set("playlist_id", source)
                    .set("user_id", alice.id)
                    .set("enabled", true),
                "id",
            )
            .await?;
        db::table("series_custom_playlist")
            .insert(
                Values::new()
                    .set("series_id", show)
                    .set("custom_playlist_id", id)
                    .set("sort", sort),
            )
            .await?;
        shows.push(show);
    }
    app.post(format!("/custom-playlists/{id}/items/series/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [shows[1].to_string(), shows[0].to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        pivot_sort("series_custom_playlist", "series_id", id, shows[1]).await?,
        Some(1.0)
    );
    assert_eq!(
        pivot_sort("series_custom_playlist", "series_id", id, shows[0]).await?,
        Some(2.0)
    );

    // The playlist's groups, renumbered 1..N
    for name in ["Sports", "News"] {
        app.post(format!("/custom-playlists/{id}/tags/groups"))
            .acting_as(&alice)
            .json(json!({"name": name}))
            .await
            .assert_redirect();
    }
    let tags: Vec<i64> = db::table("tags")
        .filter(col("type").eq(uuid.as_str()))
        .order_by(col("id").asc())
        .pluck("id")
        .await?;
    app.get(format!("/custom-playlists/{id}/edit?activeTab=groups"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("reorder", format!("/custom-playlists/{id}/tags/groups/reorder"))
        .equals("table.rows.0.cells.name", "Sports");
    app.post(format!("/custom-playlists/{id}/tags/groups/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [tags[1].to_string(), tags[0].to_string()]}))
        .await
        .assert_redirect();
    app.get(format!("/custom-playlists/{id}/edit?activeTab=groups"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.name", "News")
        .equals("table.rows.1.cells.name", "Sports");

    // Someone else's playlist isn't theirs to sort
    let bob = user("bob@example.com").await?;
    app.post(format!("/custom-playlists/{id}/items/live/reorder"))
        .acting_as(&bob)
        .json(json!({"order": [first.to_string()]}))
        .await
        .assert_not_found();
    app.post(format!("/custom-playlists/{id}/tags/groups/reorder"))
        .acting_as(&bob)
        .json(json!({"order": [tags[0].to_string()]}))
        .await
        .assert_not_found();
    Ok(())
}
