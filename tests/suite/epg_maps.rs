//! EPG Maps: the user's mapping runs, Map EPG to Playlist, Undo EPG Map, the edit form, the
//! switches, Run Now, Restart Now and delete.

use app::jobs::StartEpgMap;
use app::models::User;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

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

async fn epg(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn playlist(user: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id),
            "id",
        )
        .await
}

async fn group(user: &User, playlist_id: i64, name: &str, kind: &str) -> laravel::Result<i64> {
    db::table("groups")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("type", kind)
                .set("user_id", user.id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await
}

async fn map(user: &User, epg_id: i64, playlist_id: Option<i64>, values: Values) -> laravel::Result<i64> {
    db::table("epg_maps")
        .insert_get_id(
            values
                .set("name", "Guide -> Provider mapping")
                .set("uuid", laravel::str::uuid())
                .set("user_id", user.id)
                .set("epg_id", epg_id)
                .set("playlist_id", playlist_id)
                .set("created_at", laravel::now()),
            "id",
        )
        .await
}

async fn column<T: laravel::db::Decode + Send + 'static>(map_id: i64, name: &str) -> laravel::Result<T> {
    db::table("epg_maps")
        .filter(col("id").eq(map_id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn users_list_their_own_maps(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let provider = playlist(&alice, "Provider").await?;
    let news = group(&alice, provider, "News", "live").await?;
    let done = map(
        &alice,
        guide,
        Some(provider),
        Values::new()
            .set("status", "completed")
            .set("progress", 100.0)
            .set("total_channel_count", 40)
            .set("mapped_count", 12)
            .set("sync_time", 75.0)
            .set("group_ids", json!([news]))
            .set(
                "settings",
                json!({"use_regex": true, "exclude_prefixes": ["US: "], "similarity_threshold": 80}),
            ),
    )
    .await?;
    map(&alice, guide, None, Values::new().set("status", "processing")).await?;
    let theirs = epg(&bob, "Bob's").await?;
    map(&bob, theirs, None, Values::new()).await?;

    app.get("/epg-maps?sort=name&direction=asc")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("epg-maps/Index")
        .equals("table.pagination.total", 2)
        .equals("table.rows.0.key", done.to_string())
        .equals("table.rows.0.cells.status", "Completed")
        .equals("table.rows.0.cells.group_ids", "1")
        .equals("table.rows.0.cells.total_channel_count", 40)
        .equals("table.rows.0.cells.mapped_count", 12)
        .equals("table.rows.0.cells.sync_time", "00:01:15")
        .equals("table.rows.0.actions", json!(["delete", "edit", "run", "review"]))
        .equals("table.rows.0.values.group_ids", json!([news.to_string()]))
        .equals("table.rows.0.values.use_regex", true)
        .equals("table.rows.0.values.exclude_prefixes", json!(["US: "]))
        .equals("table.rows.0.values.similarity_threshold", "80")
        .equals("table.rows.0.values.playlist_id", provider.to_string())
        // A custom channel mapping has no switches, and a running one restarts
        .equals("table.rows.1.cells.group_ids", "All")
        .equals("table.rows.1.actions", json!(["delete", "edit", "restart"]))
        .equals("table.rows.1.disabled", json!(["override", "recurring"]))
        .equals("table.poll", 3);

    // The groups field's options: the playlist's named live groups
    group(&alice, provider, "Movies", "vod").await?;
    let options = app
        .get(format!("/epg-maps/groups?playlist_id={provider}"))
        .acting_as(&alice)
        .await;
    options.assert_ok();
    assert_eq!(
        options.json(),
        json!([{"value": news.to_string(), "label": "News", "description": null, "icon": null}])
    );
    Ok(())
}

#[laravel::test]
async fn mapping_an_epg_to_a_playlist_queues_a_new_map(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<StartEpgMap>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let provider = playlist(&alice, "Provider").await?;
    let news = group(&alice, provider, "News", "live").await?;
    let theirs = playlist(&bob, "Bob's").await?;
    let their_group = group(&bob, theirs, "Theirs", "live").await?;

    app.post("/epg-maps")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"playlist_id": provider}))
        .await
        .assert_invalid(&["epg_id"]);
    app.post("/epg-maps")
        .acting_as(&alice)
        .json(json!({"epg_id": guide, "playlist_id": theirs}))
        .await
        .assert_not_found();
    app.post("/epg-maps")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"epg_id": guide, "playlist_id": provider, "similarity_threshold": 101}))
        .await
        .assert_invalid(&["similarity_threshold"]);

    app.post("/epg-maps")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({
            "epg_id": guide,
            "playlist_id": provider,
            "group_ids": [news.to_string(), their_group.to_string()],
            "override": true,
            "recurring": true,
            "use_regex": false,
            "exclude_prefixes": ["US: "],
            "remove_quality_indicators": false,
            "quality_indicators": ["hd"],
            "similarity_threshold": 70,
            "fuzzy_max_distance": 25,
            "exact_match_distance": 8,
        }))
        .await
        .assert_redirect_to("/epg-maps");

    let id: i64 = db::table("epg_maps").value::<i64>("id").await?.or_abort(404)?;
    assert_eq!(column::<String>(id, "name").await?, "Guide -> Provider mapping");
    assert_eq!(column::<String>(id, "status").await?, "processing");
    assert!(column::<bool>(id, "override").await?);
    assert!(column::<bool>(id, "recurring").await?);
    assert_eq!(column::<Value>(id, "group_ids").await?, json!([news]));
    let settings = column::<Value>(id, "settings").await?;
    assert_eq!(settings["exclude_prefixes"], json!(["US: "]));
    assert_eq!(settings["similarity_threshold"], json!(70));
    // A hidden field isn't saved
    assert!(settings.get("quality_indicators").is_none());
    queue.assert_pushed_where::<StartEpgMap>(|job| {
        job.epg_map_id == id && job.epg_id == guide && job.playlist_id == Some(provider)
    });
    Ok(())
}

#[laravel::test]
async fn undoing_a_map_clears_the_playlists_live_channels(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let provider = playlist(&alice, "Provider").await?;
    let theirs = playlist(&bob, "Bob's").await?;
    let epg_channel: i64 = db::table("epg_channels")
        .insert_get_id(
            Values::new()
                .set("name", "News")
                .set("channel_id", "news")
                .set("epg_id", guide)
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    let mut channels = Vec::new();
    for is_vod in [false, true] {
        channels.push(
            db::table("channels")
                .insert_get_id(
                    Values::new()
                        .set("name", "Channel")
                        .set("user_id", alice.id)
                        .set("playlist_id", provider)
                        .set("is_vod", is_vod)
                        .set("epg_channel_id", epg_channel),
                    "id",
                )
                .await?,
        );
    }

    app.post("/epg-maps/unmap")
        .acting_as(&alice)
        .json(json!({"playlist_id": theirs}))
        .await
        .assert_not_found();
    app.post("/epg-maps/unmap")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"playlist_id": provider}))
        .await
        .assert_redirect_to("/epg-maps");

    let mapped = |id: i64| async move {
        db::table("channels")
            .filter(col("id").eq(id))
            .value::<Option<i64>>("epg_channel_id")
            .await
            .map(Option::flatten)
    };
    assert_eq!(mapped(channels[0]).await?, None);
    assert_eq!(mapped(channels[1]).await?, Some(epg_channel));
    Ok(())
}

#[laravel::test]
async fn editing_a_map_saves_its_groups_switches_and_settings(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let provider = playlist(&alice, "Provider").await?;
    let news = group(&alice, provider, "News", "live").await?;
    let mapped = map(&alice, guide, Some(provider), Values::new().set("status", "completed")).await?;
    let custom = map(&alice, guide, None, Values::new().set("status", "completed")).await?;
    let theirs = epg(&bob, "Bob's").await?;
    let their_map = map(&bob, theirs, None, Values::new()).await?;

    app.put(format!("/epg-maps/{their_map}"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_not_found();
    app.put(format!("/epg-maps/{mapped}"))
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({
            "playlist_id": provider.to_string(),
            "group_ids": [news.to_string()],
            "override": true,
            "advanced": true,
            "remove_quality_indicators": true,
            "quality_indicators": ["raw"],
            "similarity_threshold": 60,
        }))
        .await
        .assert_redirect_to("/epg-maps");
    assert!(column::<bool>(mapped, "override").await?);
    assert_eq!(column::<Value>(mapped, "group_ids").await?, json!([news]));
    let settings = column::<Value>(mapped, "settings").await?;
    assert_eq!(settings["quality_indicators"], json!(["raw"]));
    assert_eq!(settings["similarity_threshold"], json!(60));

    // With the advanced settings hidden (not sent), the map keeps them, and its form starts with
    // them shown
    app.put(format!("/epg-maps/{mapped}"))
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"playlist_id": provider.to_string(), "use_regex": true}))
        .await
        .assert_redirect_to("/epg-maps");
    let settings = column::<Value>(mapped, "settings").await?;
    assert_eq!(settings["use_regex"], json!(true));
    assert_eq!(settings["quality_indicators"], json!(["raw"]));
    assert_eq!(settings["similarity_threshold"], json!(60));

    // A custom channel mapping keeps its switches off
    app.put(format!("/epg-maps/{custom}"))
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"override": true, "recurring": true}))
        .await
        .assert_redirect_to("/epg-maps");
    assert!(!column::<bool>(custom, "override").await?);
    app.put(format!("/epg-maps/{custom}/flags"))
        .acting_as(&alice)
        .json(json!({"recurring": true}))
        .await
        .assert_forbidden();

    app.put(format!("/epg-maps/{mapped}/flags"))
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"recurring": true}))
        .await
        .assert_redirect_to("/epg-maps");
    assert!(column::<bool>(mapped, "recurring").await?);
    Ok(())
}

#[laravel::test]
async fn running_restarting_and_deleting_maps(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<StartEpgMap>();
    let alice = user("alice@example.com").await?;
    let guide = epg(&alice, "Guide").await?;
    let provider = playlist(&alice, "Provider").await?;
    let done = map(
        &alice,
        guide,
        Some(provider),
        Values::new().set("status", "completed").set("progress", 100.0),
    )
    .await?;
    let stuck = map(
        &alice,
        guide,
        Some(provider),
        Values::new().set("status", "processing").set("processing", true),
    )
    .await?;

    // Run Now skips a map that's still running; Restart Now doesn't
    app.post("/epg-maps/run")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"keys": [done.to_string(), stuck.to_string()]}))
        .await
        .assert_redirect_to("/epg-maps");
    queue.assert_pushed_times::<StartEpgMap>(1);
    assert_eq!(column::<String>(done, "status").await?, "processing");
    assert_eq!(column::<f64>(done, "progress").await?, 0.0);

    app.post(format!("/epg-maps/{stuck}/restart"))
        .acting_as(&alice)
        .from("/epg-maps")
        .await
        .assert_redirect_to("/epg-maps");
    queue.assert_pushed_times::<StartEpgMap>(2);
    assert!(!column::<bool>(stuck, "processing").await?);

    app.delete(format!("/epg-maps/{done}"))
        .acting_as(&alice)
        .from("/epg-maps")
        .await
        .assert_redirect_to("/epg-maps");
    app.delete("/epg-maps")
        .acting_as(&alice)
        .from("/epg-maps")
        .json(json!({"keys": [stuck.to_string()]}))
        .await
        .assert_redirect_to("/epg-maps");
    assert!(!db::table("epg_maps").exists().await?);
    Ok(())
}
