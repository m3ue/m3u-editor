//! Groups and VOD Groups: the playlist tabs, the counts, the inline cells and switch, new and
//! merged groups, the actions on a group's channels, and the edit page.

use app::jobs::{
    AddGroupsToCustomPlaylist, FindAndReplace, MergePlaylistChannels, ProcessVodMetadata, ReclassifyTmdbGenres,
    RunFollowUps, Unmerge,
};
use app::models::User;
use app::playlist::follow_ups::FollowUp;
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

/// A live group row's menu actions, then `rest`.
fn live_menu(rest: &[&str]) -> Vec<String> {
    [
        "add_to_custom_playlist",
        "add_to_bouquet",
        "move",
        "stream_profile",
        "recount",
        "sort",
        "merge",
        "unmerge",
        "enable",
        "disable",
    ]
    .iter()
    .chain(rest)
    .map(|name| (*name).to_owned())
    .collect()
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
        .equals("table.rows.0.actions", json!(live_menu(&["edit"])))
        .equals("table.rows.1.cells.live_channels_count", 1)
        .equals("table.rows.1.cells.children_count", 1)
        .equals(
            "table.rows.1.actions",
            json!(live_menu(&["edit", "delete", "manage_children"])),
        )
        .equals("table.rows.1.values.children", json!([local.to_string()]))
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

#[laravel::test]
async fn adding_groups_to_custom_playlists_bouquets_and_merged_groups(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<AddGroupsToCustomPlaylist>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let other = playlist(&alice, "Other", Values::new()).await?;
    let news = group(&alice, provider, "News", Values::new().set("type", "live")).await?;
    let sports = group(&alice, provider, "Sports", Values::new().set("type", "live")).await?;
    let elsewhere = group(&alice, other, "Elsewhere", Values::new().set("type", "live")).await?;
    let merged = group(
        &alice,
        provider,
        "All",
        Values::new()
            .set("type", "live")
            .set("is_merged", true)
            .set("custom", true),
    )
    .await?;
    channel(&alice, provider, news, true, false).await?;
    let favorites = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Favorites")
            .set("uuid", laravel::str::uuid())
            .set("user_id", alice.id),
    )
    .await?;
    let theirs = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Theirs")
            .set("uuid", laravel::str::uuid())
            .set("user_id", bob.id),
    )
    .await?;

    // Add to Custom Playlist: the mode's group name is required, another user's playlist isn't found
    app.post(format!("/groups/{news}/custom-playlist"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"playlist": favorites.to_string(), "mode": "create"}))
        .await
        .assert_invalid(&["new_category"]);
    app.post(format!("/groups/{news}/custom-playlist"))
        .acting_as(&alice)
        .json(json!({"playlist": theirs.to_string(), "mode": "original"}))
        .await
        .assert_not_found();
    app.post("/groups/custom-playlist")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [sports.to_string(), news.to_string()], "playlist": favorites.to_string(), "mode": "create", "new_category": "Picks"}))
        .await
        .assert_redirect_to("/groups");
    queue.assert_pushed_where::<AddGroupsToCustomPlaylist>(|job| {
        job.request.custom_playlist_id == favorites
            && job.request.ids == vec![sports, news]
            && job.request.r#type == "channel"
            && job.request.data == json!({"playlist": favorites, "mode": "create", "new_category": "Picks"})
    });
    let categories = app
        .get(format!("/groups/custom-playlist-categories?playlist={theirs}"))
        .acting_as(&alice)
        .await;
    assert_eq!(categories.json(), json!([]));

    // Add to Bouquet: groups of the bouquet's playlist only
    let bouquet = insert(
        "bouquets",
        Values::new()
            .set("name", "Evening")
            .set("user_id", alice.id)
            .set("playlist_id", provider),
    )
    .await?;
    app.post("/groups/bouquet")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [news.to_string(), elsewhere.to_string()], "bouquet": bouquet.to_string()}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(
        db::table("bouquets")
            .filter(col("id").eq(bouquet))
            .value::<Option<serde_json::Value>>("group_selections")
            .await?
            .flatten(),
        None
    );
    app.post(format!("/groups/{news}/bouquet"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"bouquet": bouquet.to_string()}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(
        column::<serde_json::Value>("bouquets", bouquet, "group_selections").await?,
        json!({"selected_groups": ["News"]})
    );

    // Add to Merged Group skips a group of another playlist; Manage Groups sets the children
    app.post("/groups/merged-group")
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"keys": [news.to_string(), elsewhere.to_string()], "merged_group_id": merged.to_string()}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<i64>("groups", news, "parent_id").await?, merged);
    assert_eq!(
        db::table("groups")
            .filter(col("id").eq(elsewhere))
            .value::<Option<i64>>("parent_id")
            .await?
            .flatten(),
        None
    );
    let candidates = app
        .post(format!("/groups/{merged}/children-table"))
        .acting_as(&alice)
        .json(json!({"search": "s", "sort": "name"}))
        .await;
    assert_eq!(candidates.json()["total"], json!(2));
    assert_eq!(candidates.json()["rows"][0]["cells"]["parent"], json!("All"));
    assert_eq!(candidates.json()["rows"][0]["cells"]["channels_count"], json!("1"));
    app.post(format!("/groups/{merged}/children"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"children": [sports.to_string()]}))
        .await
        .assert_redirect_to("/groups");
    assert_eq!(column::<i64>("groups", sports, "parent_id").await?, merged);
    assert_eq!(
        db::table("groups")
            .filter(col("id").eq(news))
            .value::<Option<i64>>("parent_id")
            .await?
            .flatten(),
        None
    );
    app.post(format!("/groups/{news}/children"))
        .acting_as(&alice)
        .json(json!({"children": []}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn merging_and_unmerging_a_groups_channels(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>().only::<Unmerge>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let backup = playlist(&alice, "Backup", Values::new()).await?;
    let theirs = playlist(&bob, "Theirs", Values::new()).await?;
    let news = group(&alice, provider, "News", Values::new().set("type", "live")).await?;
    let movies = group(&alice, provider, "Movies", Values::new().set("type", "vod")).await?;

    // VOD groups don't merge
    app.get(format!("/vod-groups?activeTab={provider}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.key", movies.to_string())
        .equals("table.rows.0.values", json!({}));
    app.get(format!("/groups?activeTab={provider}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "table.rows.0.values.failover_playlists",
            json!([{"playlist_failover_id": null}]),
        );

    app.post(format!("/groups/{news}/merge"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"playlist_id": provider.to_string(), "failover_playlists": []}))
        .await
        .assert_invalid(&["failover_playlists"]);
    app.post(format!("/groups/{news}/merge"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"playlist_id": provider.to_string(), "failover_playlists": [{"playlist_failover_id": backup.to_string()}, {"playlist_failover_id": backup.to_string()}]}))
        .await
        .assert_invalid(&["failover_playlists.1.playlist_failover_id"]);
    app.post(format!("/groups/{news}/merge"))
        .acting_as(&alice)
        .json(json!({"playlist_id": theirs.to_string(), "failover_playlists": [{"playlist_failover_id": backup.to_string()}]}))
        .await
        .assert_not_found();
    app.post(format!("/groups/{news}/merge"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({
            "playlist_id": provider.to_string(),
            "failover_playlists": [{"playlist_failover_id": backup.to_string()}],
            "by_resolution": true,
            "exclude_disabled_groups": true,
            "fallback_name_matching_enabled": true,
            "fallback_name_matching_mode": "alias_rules",
            "fallback_alias_rules": [{"label": "BBC", "aliases": ["BBC One", "BBC1"]}],
            "priority_attributes": [{"attribute": "codec"}],
        }))
        .await
        .assert_redirect_to("/groups");
    queue.assert_pushed_where::<MergePlaylistChannels>(|job| {
        let merge = &job.merges[0];
        job.playlist_id == provider
            && merge.group_id == Some(news)
            && merge.check_resolution
            && merge.content_type == "live"
            && merge.merge_key == "stream_id"
            && merge.playlists == vec![json!({"playlist_failover_id": backup.to_string()})]
            && merge.weighted_config
                == Some(json!({
                    "priority_keywords": [],
                    "prefer_codec": null,
                    "exclude_disabled_groups": true,
                    "group_priorities": [],
                    "priority_attributes": ["codec"],
                }))
            && merge.fallback_merge_config
                == Some(json!({
                    "enabled": true,
                    "mode": "alias_rules",
                    "alias_rules": [{"label": "BBC", "aliases": ["BBC One", "BBC1"]}],
                }))
            && job.context["user_id"] == json!(alice.id)
    });

    app.post(format!("/groups/{news}/unmerge"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"reactivate_channels": true}))
        .await
        .assert_redirect_to("/groups");
    queue.assert_pushed_where::<Unmerge>(|job| {
        job.options.kind == app::playlist::unmerge::Kind::Channels
            && job.options.group_id == Some(news)
            && job.options.playlist_id.is_none()
            && job.options.reactivate
            && job.context["job"] == "App\\Jobs\\UnmergeChannels"
    });
    app.post(format!("/vod-groups/{movies}/merge"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_status(405);
    Ok(())
}

#[laravel::test]
async fn fetching_a_vod_groups_metadata(app: Application) -> laravel::Result<()> {
    let queue = queue::fake()
        .only::<ProcessVodMetadata>()
        .only::<RunFollowUps>()
        .only::<ReclassifyTmdbGenres>();
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let movies = group(&alice, provider, "Movies", Values::new().set("type", "vod")).await?;
    let first = channel(&alice, provider, movies, true, true).await?;
    channel(&alice, provider, movies, false, true).await?;
    let second = channel(&alice, provider, movies, true, true).await?;

    app.get(format!("/vod-groups?activeTab={provider}"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals(
            "table.rows.0.actions",
            json!([
                "add_to_custom_playlist",
                "add_to_bouquet",
                "move",
                "stream_profile",
                "recount",
                "sort",
                "sort_release_date",
                "process_vod",
                "fetch_tmdb_ids",
                "reclassify_tmdb_genres",
                "sync_vod",
                "enable",
                "disable",
                "edit",
            ]),
        );

    app.post(format!("/vod-groups/{movies}/process-metadata"))
        .acting_as(&alice)
        .from("/vod-groups")
        .json(json!({"overwrite_existing": true}))
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_pushed_where::<ProcessVodMetadata>(|job| job.channel_ids == Some(vec![first, second]) && job.force);

    app.post("/vod-groups/sync-strm")
        .acting_as(&alice)
        .from("/vod-groups")
        .json(json!({"keys": [movies.to_string()]}))
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::VodStrm(scope)] if scope.ids == Some(vec![first, second]) && scope.notify)
    });

    // Without a TMDB key nothing is queued
    app.post(format!("/vod-groups/{movies}/reclassify"))
        .acting_as(&alice)
        .from("/vod-groups")
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_not_pushed::<ReclassifyTmdbGenres>();
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "tmdb_api_key")
                    .set("payload", db::raw!("'\"key\"'::json")),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    app.post("/vod-groups/reclassify")
        .acting_as(&alice)
        .from("/vod-groups")
        .json(json!({"keys": [movies.to_string()]}))
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_pushed_where::<ReclassifyTmdbGenres>(|job| {
        job.kind == "vod" && job.playlist_id == provider && job.user_id == alice.id
    });
    app.post(format!("/vod-groups/{movies}/fetch-tmdb"))
        .acting_as(&alice)
        .from("/vod-groups")
        .await
        .assert_redirect_to("/vod-groups");
    queue.assert_pushed_where::<RunFollowUps>(|job| {
        matches!(&job.steps[..], [FollowUp::TmdbLookup(lookup)]
            if lookup.scope.vod_group_ids == Some(vec![json!(movies)]) && lookup.user_id == Some(alice.id))
    });
    Ok(())
}

#[laravel::test]
async fn reclassifying_without_a_tmdb_key_moves_nothing_and_tells_the_user(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let movies = group(&alice, provider, "Movies", Values::new().set("type", "vod")).await?;
    let movie = channel(&alice, provider, movies, true, true).await?;
    for kind in ["vod", "series"] {
        ReclassifyTmdbGenres {
            kind: kind.to_owned(),
            playlist_id: provider,
            user_id: alice.id,
        }
        .dispatch_sync()
        .await?;
    }
    assert_eq!(column::<i64>("channels", movie, "group_id").await?, movies);
    let mut titles: Vec<String> = db::table("notifications")
        .filter(col("notifiable_id").eq(alice.id))
        .pluck(db::raw!("data::json->>'title'"))
        .await?;
    titles.sort();
    assert_eq!(titles, vec!["Categories Reclassified", "Groups Reclassified"]);
    Ok(())
}

#[laravel::test]
async fn editing_a_group(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let provider = playlist(&alice, "Provider", Values::new()).await?;
    let news = group(&alice, provider, "News", Values::new().set("type", "live")).await?;
    let sports = group(&alice, provider, "Sports", Values::new().set("type", "live")).await?;
    let on = channel(&alice, provider, news, true, false).await?;
    channel(&alice, provider, news, false, false).await?;
    channel(&alice, provider, sports, true, false).await?;

    // The group's channels, on the status tabs, without the group or playlist columns
    app.get(format!("/groups/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("groups/Edit")
        .equals("title", "News")
        .equals("table_title", "Live Channels")
        .equals("form.values.name", "News")
        .equals("table.tabs.0.label", "All Live Channels")
        .equals("table.tabs.0.badge", 2)
        .equals("table.tabs.1.badge", 1)
        .equals("table.pagination.total", 2)
        .equals("table.header_actions", json!([]))
        .satisfies("table.columns", |columns: Vec<serde_json::Value>| {
            !columns
                .iter()
                .any(|column| column["name"] == "group" || column["name"] == "playlist")
        })
        .satisfies("actions.0.children", |children: Vec<serde_json::Value>| {
            let names: Vec<&str> = children.iter().filter_map(|child| child["name"].as_str()).collect();
            names.contains(&"move")
                && names.contains(&"merge")
                && !names.contains(&"stream_profile")
                && !names.contains(&"delete")
        });
    app.get(format!("/groups/{news}/edit?activeTab=enabled"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 1)
        .equals("table.rows.0.key", on.to_string());
    app.get(format!("/groups/{news}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/vod-groups/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_not_found();

    app.put(format!("/groups/{news}"))
        .acting_as(&alice)
        .json(json!({"name": "", "sort_order": 3}))
        .await
        .assert_unprocessable();
    app.put(format!("/groups/{news}"))
        .acting_as(&alice)
        .json(json!({"name": "Headlines", "sort_order": 3, "enabled": true, "aed_profile_id": null}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("groups", news, "name").await?, "Headlines");
    assert!(column::<bool>("groups", news, "enabled").await?);

    // A merged group lists its children, which detach back out
    let merged = group(
        &alice,
        provider,
        "All Sports",
        Values::new()
            .set("type", "live")
            .set("is_merged", true)
            .set("custom", true),
    )
    .await?;
    db::table("groups")
        .filter(col("id").eq(sports))
        .update(Values::new().set("parent_id", merged))
        .await?;
    app.get(format!("/groups/{merged}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table_title", "Merged Groups")
        .equals("table.rows.0.key", sports.to_string())
        .equals("table.rows.0.cells.channels_count", 1)
        .equals("values.children", json!([sports.to_string()]))
        .equals("actions.0.name", "manage_children")
        .satisfies("form.tabs.0.sections.0.fields", |fields: Vec<serde_json::Value>| {
            !fields.iter().any(|field| field["name"] == "enabled")
        });
    app.post(format!("/groups/{sports}/detach"))
        .acting_as(&alice)
        .json(json!({}))
        .await
        .assert_redirect();
    let parent = db::table("groups")
        .filter(col("id").eq(sports))
        .value::<Option<i64>>("parent_id")
        .await?
        .flatten();
    assert_eq!(parent, None);

    // A custom group's page deletes back to the list
    app.delete(format!("/groups/{merged}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/groups");
    Ok(())
}

/// A numeric sort column's value, `-1` when it's empty.
async fn sort_value(table: &str, id: i64, name: &str) -> laravel::Result<f64> {
    Ok(column::<Option<laravel::numeric::Decimal>>(table, id, name)
        .await?
        .and_then(|value| value.to_string().parse().ok())
        .unwrap_or(-1.0))
}

async fn sorted_channel(user: &User, playlist: i64, group: i64, sort: f64, vod: bool) -> laravel::Result<i64> {
    let id = channel(user, playlist, group, true, vod).await?;
    db::table("channels")
        .filter(col("id").eq(id))
        .update(Values::new().set("sort", sort))
        .await?;
    Ok(id)
}

#[laravel::test]
async fn dragging_groups_and_their_channels_into_a_new_order(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let live = || Values::new().set("type", "live");

    // Group Auto Sort on: the provider's groups keep their order, the custom ones move among
    // the sort orders they held
    let locked = playlist(&alice, "Locked", Values::new().set("auto_sort_groups", true)).await?;
    let provider = group(&alice, locked, "Provider", live().set("sort_order", 1)).await?;
    let first = group(
        &alice,
        locked,
        "First",
        live().set("sort_order", 9999).set("custom", true),
    )
    .await?;
    let second = group(
        &alice,
        locked,
        "Second",
        live().set("sort_order", 9999).set("custom", true),
    )
    .await?;
    let response = app.get(format!("/groups?activeTab={locked}")).acting_as(&alice).await;
    response
        .assert_ok()
        .assert_inertia()
        .component("groups/Index")
        .equals("reorder", "/groups/reorder")
        .equals("table.rows.0.cells.name", "Provider")
        .equals("table.rows.0.sortable", false)
        .equals("table.rows.1.sortable", true);
    app.post("/groups/reorder")
        .acting_as(&alice)
        .json(json!({"order": [second.to_string(), provider.to_string(), first.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("groups", provider, "sort_order").await?, 1.0);
    assert_eq!(sort_value("groups", second, "sort_order").await?, 9999.0);
    assert_eq!(sort_value("groups", first, "sort_order").await?, 10000.0);

    // Group Auto Sort off: every group moves, each taking a sort order the list held
    let open = playlist(&alice, "Open", Values::new().set("auto_sort_groups", false)).await?;
    let news = group(&alice, open, "News", live().set("sort_order", 10)).await?;
    let sports = group(&alice, open, "Sports", live().set("sort_order", 20)).await?;
    let movies = group(&alice, open, "Movies", live().set("sort_order", 30)).await?;
    app.post("/groups/reorder")
        .acting_as(&alice)
        .json(json!({"order": [movies.to_string(), news.to_string(), sports.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("groups", movies, "sort_order").await?, 10.0);
    assert_eq!(sort_value("groups", news, "sort_order").await?, 20.0);
    assert_eq!(sort_value("groups", sports, "sort_order").await?, 30.0);

    // A group's channels swap the sort orders they held; another group's channel between them
    // keeps its own
    let one = sorted_channel(&alice, open, news, 5.0, false).await?;
    let two = sorted_channel(&alice, open, news, 6.0, false).await?;
    let three = sorted_channel(&alice, open, news, 8.0, false).await?;
    let elsewhere = sorted_channel(&alice, open, sports, 7.0, false).await?;
    app.get(format!("/groups/{news}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("reorder", format!("/groups/{news}/reorder"));
    // The page held one and three (two filtered out), dragged to three, one
    app.post(format!("/groups/{news}/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [three.to_string(), one.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("channels", three, "sort").await?, 5.0);
    assert_eq!(sort_value("channels", two, "sort").await?, 6.0);
    assert_eq!(sort_value("channels", one, "sort").await?, 8.0);
    assert_eq!(sort_value("channels", elsewhere, "sort").await?, 7.0);

    // A merged group's children renumbered 1..N
    let merged = group(
        &alice,
        open,
        "Merged",
        live().set("is_merged", true).set("custom", true),
    )
    .await?;
    for child in [sports, movies] {
        db::table("groups")
            .filter(col("id").eq(child))
            .update(Values::new().set("parent_id", merged))
            .await?;
    }
    app.post(format!("/groups/{merged}/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [movies.to_string(), sports.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("groups", movies, "sort_order").await?, 1.0);
    assert_eq!(sort_value("groups", sports, "sort_order").await?, 2.0);

    // A VOD group's channels
    let vod = group(
        &alice,
        open,
        "Films",
        Values::new().set("type", "vod").set("sort_order", 1),
    )
    .await?;
    let early = sorted_channel(&alice, open, vod, 1.0, true).await?;
    let late = sorted_channel(&alice, open, vod, 2.0, true).await?;
    app.get("/vod-groups")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("reorder", "/vod-groups/reorder");
    app.post(format!("/vod-groups/{vod}/reorder"))
        .acting_as(&alice)
        .json(json!({"order": [late.to_string(), early.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(sort_value("channels", late, "sort").await?, 1.0);
    assert_eq!(sort_value("channels", early, "sort").await?, 2.0);

    // Someone else's groups aren't theirs to sort
    let eve = user("eve@example.com").await?;
    app.post("/groups/reorder")
        .acting_as(&eve)
        .json(json!({"order": [news.to_string()]}))
        .await
        .assert_not_found();
    app.post(format!("/groups/{news}/reorder"))
        .acting_as(&eve)
        .json(json!({"order": [one.to_string()]}))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test]
async fn sports_only_groups_stay_out_of_output_scope(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let source = playlist(&alice, "Provider", Values::new()).await?;
    let regular = group(&alice, source, "News", Values::new().set("type", "live")).await?;
    let sports = group(&alice, source, "NFL", Values::new().set("type", "live")).await?;
    let regular_channel = sorted_channel(&alice, source, regular, 1.0, false).await?;
    let sports_channel = sorted_channel(&alice, source, sports, 2.0, false).await?;

    app.put(format!("/groups/{sports}/flags"))
        .acting_as(&alice)
        .from("/groups")
        .json(json!({"sports_only": true}))
        .await
        .assert_redirect_to("/groups");
    assert!(column::<bool>("groups", sports, "sports_only").await?);

    let output = app::playlist::output::find(app::playlist::output::Kind::Standard, source)
        .await?
        .or_abort(404)?;
    let visible: Vec<i64> = app::playlist::output::channels::scope(&output, app::playlist::output::channels::Vod::None)
        .await?
        .pluck("channels.id")
        .await?;
    let matching: Vec<i64> = app::playlist::output::channels::scope_including_sports_only(
        &output,
        app::playlist::output::channels::Vod::None,
    )
    .await?
    .pluck("channels.id")
    .await?;

    assert_eq!(visible, vec![regular_channel]);
    assert!(matching.contains(&regular_channel));
    assert!(matching.contains(&sports_channel));
    Ok(())
}

#[laravel::test]
async fn sports_only_channels_enrich_sports_api_and_stay_isolated(app: Application) -> laravel::Result<()> {
    let from = app::support::app_time::instant().as_second() - 3600;
    let to = from + 86_400;
    let game_start = laravel::time::Timestamp::from_second(from + 7200)
        .expect("valid timestamp")
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .strftime("%Y-%m-%dT%H:%MZ")
        .to_string();
    let _http = laravel::http::client::fake().with(
        "*",
        json!({
            "events": [{
                "id": "9001",
                "date": game_start,
                "name": "Kansas City Chiefs at Buffalo Bills",
                "status": {"type": {"state": "pre", "shortDetail": "Pre", "name": "STATUS_SCHEDULED"}},
                "competitions": [{
                    "competitors": [
                        {"homeAway": "home", "team": {"id": "2", "displayName": "Buffalo Bills", "abbreviation": "BUF"}},
                        {"homeAway": "away", "team": {"id": "12", "displayName": "Kansas City Chiefs", "abbreviation": "KC"}},
                    ],
                }],
            }],
        }),
    );

    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("sports_espn_enabled"))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", "sports_espn_enabled")
                    .set("payload", db::Json(json!(true))),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;

    let alice = user("alice-sports@example.com").await?;
    let bob = user("bob-sports@example.com").await?;
    let alice_uuid = laravel::str::uuid().to_string();
    let bob_uuid = laravel::str::uuid().to_string();
    let alice_playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Alice Provider")
            .set("uuid", alice_uuid.clone())
            .set("user_id", alice.id)
            .set("xapi_enabled", true)
            .set("default_auth_mode", "uuid"),
    )
    .await?;
    let bob_playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Bob Provider")
            .set("uuid", bob_uuid.clone())
            .set("user_id", bob.id)
            .set("xapi_enabled", true)
            .set("default_auth_mode", "uuid"),
    )
    .await?;

    let regular_group = group(&alice, alice_playlist, "News", Values::new().set("type", "live")).await?;
    let sports_group = group(
        &alice,
        alice_playlist,
        "NFL",
        Values::new().set("type", "live").set("sports_only", true),
    )
    .await?;
    let regular_channel = insert(
        "channels",
        Values::new()
            .set("name", "Local News")
            .set("title", "Local News")
            .set("url", "https://provider.secret/token/news.ts")
            .set("user_id", alice.id)
            .set("playlist_id", alice_playlist)
            .set("group_id", regular_group)
            .set("enabled", true)
            .set("is_vod", false),
    )
    .await?;
    let sports_channel = insert(
        "channels",
        Values::new()
            .set("name", "Chiefs vs Bills")
            .set("title", "Kansas City Chiefs at Buffalo Bills")
            .set("url", "https://provider.secret/token/sports.ts")
            .set("logo", "https://logos.example.com/nfl.png")
            .set("user_id", alice.id)
            .set("playlist_id", alice_playlist)
            .set("group_id", sports_group)
            .set("enabled", true)
            .set("is_vod", false),
    )
    .await?;
    let disabled_sports_channel = insert(
        "channels",
        Values::new()
            .set("name", "Disabled Game")
            .set("title", "Kansas City Chiefs at Buffalo Bills")
            .set("url", "https://provider.secret/token/disabled.ts")
            .set("user_id", alice.id)
            .set("playlist_id", alice_playlist)
            .set("group_id", sports_group)
            .set("enabled", false)
            .set("is_vod", false),
    )
    .await?;

    // Clear any leftover cache entries from earlier test runs whose DB IDs restarted.
    let alice_output = app::playlist::output::find(app::playlist::output::Kind::Standard, alice_playlist)
        .await?
        .or_abort(404)?;
    let bob_output = app::playlist::output::find(app::playlist::output::Kind::Standard, bob_playlist)
        .await?
        .or_abort(404)?;
    let leagues = vec!["football/nfl".to_owned()];
    let from_ts = laravel::time::Timestamp::from_second(from).expect("valid timestamp");
    let to_ts = laravel::time::Timestamp::from_second(to).expect("valid timestamp");
    app::sports::channels::forget(&alice_output, &leagues, from_ts, to_ts).await;
    app::sports::channels::forget(&bob_output, &leagues, from_ts, to_ts).await;

    let alice_user = app::support::url::rawurlencode(&alice.name);
    let alice_pass = app::support::url::rawurlencode(&alice_uuid);
    let bob_user = app::support::url::rawurlencode(&bob.name);
    let bob_pass = app::support::url::rawurlencode(&bob_uuid);

    // 1. Panel advertises the enriched_channels capability.
    let panel = app
        .get(format!("/player_api.php?username={alice_user}&password={alice_pass}"))
        .await;
    panel.assert_ok();
    assert_eq!(panel.json()["m3u_editor"]["sports"]["enriched_channels"], json!(true));

    // 2. Live categories and streams still omit sports_only groups/channels.
    let categories = app
        .get(format!(
            "/player_api.php?username={alice_user}&password={alice_pass}&action=get_live_categories"
        ))
        .await;
    categories.assert_ok();
    let categories_json = categories.json();
    let cat_names: Vec<&str> = categories_json
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["category_name"].as_str())
        .collect();
    assert_eq!(cat_names, vec!["News"]);

    let streams = app
        .get(format!(
            "/player_api.php?username={alice_user}&password={alice_pass}&action=get_live_streams"
        ))
        .await;
    streams.assert_ok();
    let stream_ids: Vec<i64> = streams
        .json()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["stream_id"].as_i64())
        .collect();
    assert_eq!(stream_ids, vec![regular_channel]);

    // 3. get_sports_channels includes Alice's enabled sports_only channel with enriched fields
    //    and never leaks the raw upstream URL or disabled channel.
    let sports_response = app
        .get(format!(
            "/player_api.php?username={alice_user}&password={alice_pass}&action=get_sports_channels&leagues=football/nfl&from={from}&to={to}"
        ))
        .await;
    sports_response.assert_ok();
    let body = sports_response.json();
    let matches = body["channels"]["football/nfl:9001"]
        .as_array()
        .expect("matched game channels");
    assert_eq!(matches.len(), 1);
    let entry = &matches[0];
    assert_eq!(entry["stream_id"], json!(sports_channel));
    assert_eq!(entry["program_title"], json!(null));
    assert_eq!(entry["name"], json!("Kansas City Chiefs at Buffalo Bills"));
    assert_eq!(entry["stream_icon"], json!("https://logos.example.com/nfl.png"));
    assert_eq!(entry["container_extension"], json!("ts"));
    let play_url = entry["url"].as_str().expect("enriched url");
    assert!(
        play_url.ends_with(&format!("/live/{alice_user}/{alice_pass}/{sports_channel}.ts")),
        "unexpected play url: {play_url}"
    );
    assert!(!body.to_string().contains("provider.secret"));

    // 4. Cross-user isolation: Bob cannot see Alice's sports_only channel.
    let bob_sports = app
        .get(format!(
            "/player_api.php?username={bob_user}&password={bob_pass}&action=get_sports_channels&leagues=football/nfl&from={from}&to={to}"
        ))
        .await;
    bob_sports.assert_ok();
    assert_eq!(bob_sports.json()["channels"], json!({}));

    // 5. Playback authorization: Alice can play her enabled sports_only channel; Bob cannot,
    //    and disabled sports_only channels remain blocked.
    app.get(format!("/live/{alice_user}/{alice_pass}/{sports_channel}.ts"))
        .await
        .assert_status(302);
    app.get(format!("/live/{bob_user}/{bob_pass}/{sports_channel}.ts"))
        .await
        .assert_forbidden();
    app.get(format!("/live/{alice_user}/{alice_pass}/{disabled_sports_channel}.ts"))
        .await
        .assert_forbidden();

    Ok(())
}
