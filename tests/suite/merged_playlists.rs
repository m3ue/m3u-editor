//! Merged Playlists: the list with its counts, the create and edit form, the source playlists'
//! attach, content types and detach, and the delete.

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
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn source(owner: &User, name: &str) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await
}

async fn channel(playlist_id: i64, owner: &User, name: &str, is_vod: bool, enabled: bool) -> laravel::Result<()> {
    db::table("channels")
        .insert(
            Values::new()
                .set("name", name)
                .set("title", name)
                .set("playlist_id", playlist_id)
                .set("user_id", owner.id)
                .set("is_vod", is_vod)
                .set("enabled", enabled),
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn a_merged_playlist_is_created_edited_and_deleted(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;

    app.get("/merged-playlists/create")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("merged-playlists/Edit")
        .equals("form.values.streams", 1)
        .equals("form.values.id_channel_by", "stream_id");
    app.post("/merged-playlists")
        .acting_as(&alice)
        .json(json!({
            "name": "Everything",
            "user_agent": "VLC",
            "hdhr_enabled": true,
            "m3u_enabled": true,
            "xapi_enabled": true,
            "xmltv_enabled": true,
            "streams": 2,
            "available_streams": 0,
            "id_channel_by": "stream_id",
        }))
        .await
        .assert_redirect();
    let (id, uuid): (i64, String) = db::table("merged_playlists")
        .select(["id", "uuid"])
        .filter(col("user_id").eq(alice.id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(uuid.len(), 36);

    // Someone else's is out of reach
    app.get(format!("/merged-playlists/{id}/edit"))
        .acting_as(&bob)
        .await
        .assert_not_found();
    app.get(format!("/merged-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("form.values.name", "Everything")
        .equals("form.values.streams", 2)
        .equals("table.pagination.total", 0);

    app.put(format!("/merged-playlists/{id}"))
        .acting_as(&alice)
        .json(json!({"name": "All of it", "uuid": "all-of-it", "short_urls_enabled": false}))
        .await
        .assert_redirect();
    let (name, uuid): (String, String) = db::table("merged_playlists")
        .select(["name", "uuid"])
        .filter(col("id").eq(id))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((name.as_str(), uuid.as_str()), ("All of it", "all-of-it"));

    // An identifier another playlist has is refused
    let taken = source(&alice, "Taken").await?;
    let taken_uuid: String = db::table("playlists")
        .filter(col("id").eq(taken))
        .value("uuid")
        .await?
        .or_abort(404)?;
    app.put(format!("/merged-playlists/{id}"))
        .acting_as(&alice)
        .json(json!({"uuid": taken_uuid}))
        .await
        .assert_invalid(&["uuid"]);

    app.delete(format!("/merged-playlists/{id}?to=index"))
        .acting_as(&alice)
        .await
        .assert_redirect_to("/merged-playlists");
    assert_eq!(db::table("merged_playlists").filter(col("id").eq(id)).count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn sources_are_attached_toggled_and_detached(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let first = source(&alice, "First").await?;
    let second = source(&alice, "Second").await?;
    let theirs = source(&bob, "Theirs").await?;
    channel(first, &alice, "News", false, true).await?;
    channel(first, &alice, "Sports", false, false).await?;
    channel(second, &alice, "Movie", true, true).await?;
    let id: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Merged")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", alice.id),
            "id",
        )
        .await?;

    for playlist_id in [first, second] {
        app.post(format!("/merged-playlists/{id}/playlists"))
            .acting_as(&alice)
            .json(json!({"playlist_id": playlist_id.to_string(), "include_live": true, "include_vod": true, "include_series": true, "only_unmatched": false}))
            .await
            .assert_redirect();
    }
    // Only the owner's playlists, once each
    app.post(format!("/merged-playlists/{id}/playlists"))
        .acting_as(&alice)
        .json(json!({"playlist_id": theirs.to_string()}))
        .await
        .assert_invalid(&["playlist_id"]);
    app.post(format!("/merged-playlists/{id}/playlists"))
        .acting_as(&alice)
        .json(json!({"playlist_id": first.to_string()}))
        .await
        .assert_invalid(&["playlist_id"]);

    app.get("/merged-playlists")
        .acting_as(&alice)
        .await
        .assert_ok()
        .assert_inertia()
        .component("merged-playlists/Index")
        .equals("table.rows.0.cells.live_channels_count", 2)
        .equals("table.rows.0.descriptions.live_channels_count", "Enabled: 1")
        .equals("table.rows.0.cells.vod_channels_count", 1);

    // The second source stops contributing VOD
    app.put(format!("/merged-playlists/{id}/playlists/{second}"))
        .acting_as(&alice)
        .json(json!({"include_live": true, "include_vod": false, "include_series": true, "only_unmatched": false}))
        .await
        .assert_redirect();
    app.get("/merged-playlists")
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.rows.0.cells.vod_channels_count", 0);
    app.get(format!("/merged-playlists/{id}/edit"))
        .acting_as(&alice)
        .await
        .assert_inertia()
        .equals("table.pagination.total", 2);

    app.delete(format!("/merged-playlists/{id}/playlists"))
        .acting_as(&alice)
        .json(json!({"keys": [first.to_string(), second.to_string()]}))
        .await
        .assert_redirect();
    assert_eq!(
        db::table("merged_playlist_playlist")
            .filter(col("merged_playlist_id").eq(id))
            .count()
            .await?,
        0
    );
    Ok(())
}

async fn catalog_show(owner: &User, playlist_id: i64, episodes: i32) -> laravel::Result<(i64, Vec<i64>)> {
    let series_id: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Test Show")
                .set("tmdb_id", "1399")
                .set("import_batch_no", "catalog-test")
                .set("user_id", owner.id)
                .set("playlist_id", playlist_id)
                .set("enabled", true)
                .set("metadata", json!({"media_server_id": "test-show"})),
            "id",
        )
        .await?;
    let season_id: i64 = db::table("seasons")
        .insert_get_id(
            Values::new()
                .set("name", "Season 1")
                .set("season_number", 1)
                .set("import_batch_no", "catalog-test")
                .set("user_id", owner.id)
                .set("playlist_id", playlist_id)
                .set("series_id", series_id),
            "id",
        )
        .await?;
    let mut ids = Vec::new();
    for number in 1..=episodes {
        ids.push(
            db::table("episodes")
                .insert_get_id(
                    Values::new()
                        .set("title", format!("Episode {number}"))
                        .set("import_batch_no", "catalog-test")
                        .set("user_id", owner.id)
                        .set("playlist_id", playlist_id)
                        .set("series_id", series_id)
                        .set("season_id", season_id)
                        .set("season", 1)
                        .set("episode_num", number)
                        .set("enabled", true)
                        .set("url", format!("http://example.test/{playlist_id}/{number}.mkv")),
                    "id",
                )
                .await?,
        );
    }
    Ok((series_id, ids))
}

#[laravel::test]
async fn unmatched_catalog_preserves_missing_episodes_with_provider_first(app: Application) -> laravel::Result<()> {
    use app::media::source_match;
    use app::models::Playlist;
    use laravel::time::tz::TimeZone;

    let owner = user("catalog@example.test").await?;
    let provider = source(&owner, "Provider").await?;
    let media = source(&owner, "Plex").await?;
    db::table("media_server_integrations")
        .insert(
            Values::new()
                .set("name", "Plex")
                .set("type", "plex")
                .set("enabled", true)
                .set("user_id", owner.id)
                .set("playlist_id", media),
        )
        .await?;
    let (provider_series, provider_episodes) = catalog_show(&owner, provider, 1).await?;
    let (local_series, local_episodes) = catalog_show(&owner, media, 2).await?;
    let uuid = laravel::str::uuid().to_string();
    let merged: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Catalog")
                .set("uuid", uuid.clone())
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    db::table("merged_playlist_playlist")
        .insert([
            Values::new()
                .set("merged_playlist_id", merged)
                .set("playlist_id", provider)
                .set("only_unmatched", false),
            Values::new()
                .set("merged_playlist_id", merged)
                .set("playlist_id", media)
                .set("only_unmatched", true),
        ])
        .await?;

    let rebuilt = source_match::rebuild_for_playlist(provider, &TimeZone::UTC)
        .await?
        .or_abort(404)?;
    assert_eq!(rebuilt.episodes, 1);
    assert!(!Playlist::find_or_fail(provider).await?.prefer_media_server_sources);
    let api = format!("/player_api.php?username={}&password={uuid}", owner.name);
    app.get(format!("{api}&action=get_series"))
        .await
        .assert_ok()
        .assert_json_count(2);
    app.get(format!("{api}&action=get_series_info&series_id={local_series}"))
        .await
        .assert_ok()
        .assert_json_count_at("episodes.1", 1)
        .assert_json_path("episodes.1.0.id", local_episodes[1].to_string());

    db::table("episodes")
        .filter(col("id").eq(provider_episodes[0]))
        .update(Values::new().set("enabled", false))
        .await?;
    app.get(format!("{api}&action=get_series_info&series_id={local_series}"))
        .await
        .assert_ok()
        .assert_json_count_at("episodes.1", 2);

    db::table("episodes")
        .filter(col("id").eq(provider_episodes[0]))
        .update(Values::new().set("enabled", true))
        .await?;
    db::table("episodes")
        .filter(col("id").eq(local_episodes[1]))
        .update(Values::new().set("enabled", false))
        .await?;
    app.get(format!("{api}&action=get_series"))
        .await
        .assert_ok()
        .assert_json_count(1)
        .assert_json_path("0.series_id", provider_series);

    db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(merged) & col("playlist_id").eq(media))
        .update(Values::new().set("only_unmatched", false))
        .await?;
    let rebuilt = source_match::rebuild_for_playlist(provider, &TimeZone::UTC)
        .await?
        .or_abort(404)?;
    assert_eq!(rebuilt.episodes, 0);
    assert!(
        !db::table("media_source_matches")
            .filter(col("playlist_id").eq(provider))
            .exists()
            .await?
    );
    Ok(())
}

#[laravel::test]
async fn merged_source_edits_do_not_rebuild_another_owners_playlist(app: Application) -> laravel::Result<()> {
    let owner = user("owner@example.test").await?;
    let other = user("other@example.test").await?;
    let foreign_source = source(&other, "Other provider").await?;
    db::table("playlists")
        .filter(col("id").eq(foreign_source))
        .update(Values::new().set("prefer_media_server_sources", true))
        .await?;
    let merged: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Catalog")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", owner.id),
            "id",
        )
        .await?;
    let queue = laravel::queue::fake();
    app.delete(format!("/merged-playlists/{merged}/playlists/{foreign_source}"))
        .acting_as(&owner)
        .await
        .assert_redirect();
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn an_unmatched_source_loses_only_what_a_provider_serves(app: Application) -> laravel::Result<()> {
    let owner = user("partial@example.test").await?;
    let provider = source(&owner, "Provider").await?;
    let media = source(&owner, "Plex").await?;
    db::table("media_server_integrations")
        .insert(
            Values::new()
                .set("name", "Plex")
                .set("type", "plex")
                .set("enabled", true)
                .set("user_id", owner.id)
                .set("playlist_id", media),
        )
        .await?;
    catalog_show(&owner, provider, 1).await?;
    let (show, _) = catalog_show(&owner, media, 1).await?;
    // Season 2 has an episode the provider lacks, and season 3 has none yet
    let mut seasons = Vec::new();
    for number in [2, 3] {
        let id: i64 = db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("name", format!("Season {number}"))
                    .set("season_number", number)
                    .set("import_batch_no", "catalog-test")
                    .set("user_id", owner.id)
                    .set("playlist_id", media)
                    .set("series_id", show),
                "id",
            )
            .await?;
        seasons.push(id);
    }
    db::table("episodes")
        .insert(
            Values::new()
                .set("title", "Only on Plex")
                .set("import_batch_no", "catalog-test")
                .set("user_id", owner.id)
                .set("playlist_id", media)
                .set("series_id", show)
                .set("season_id", seasons[0])
                .set("season", 2)
                .set("episode_num", 1)
                .set("enabled", true)
                .set("url", "http://example.test/only-on-plex.mkv"),
        )
        .await?;
    // A series whose episodes load when a client first opens it
    let unfetched: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Not Fetched Yet")
                .set("tmdb_id", "42")
                .set("import_batch_no", "catalog-test")
                .set("user_id", owner.id)
                .set("playlist_id", media)
                .set("enabled", true),
            "id",
        )
        .await?;
    let uuid = laravel::str::uuid().to_string();
    let merged: i64 = db::table("merged_playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Catalog")
                .set("uuid", uuid.clone())
                .set("user_id", owner.id)
                .set("include_series_in_m3u", true),
            "id",
        )
        .await?;
    for (playlist_id, only_unmatched) in [(provider, false), (media, true)] {
        db::table("merged_playlist_playlist")
            .insert(
                Values::new()
                    .set("merged_playlist_id", merged)
                    .set("playlist_id", playlist_id)
                    .set("only_unmatched", only_unmatched),
            )
            .await?;
    }
    app::media::source_match::rebuild_for_playlist(provider, &laravel::time::tz::TimeZone::UTC).await?;

    let api = format!("/player_api.php?username={}&password={uuid}", owner.name);
    let listed = app.get(format!("{api}&action=get_series")).await.assert_ok().text();
    let listed: Vec<serde_json::Value> = serde_json::from_str(&listed)?;
    let ids: Vec<_> = listed.iter().map(|series| series["series_id"].clone()).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&json!(show)) && ids.contains(&json!(unfetched)));

    app.get(format!("{api}&action=get_series_info&series_id={show}"))
        .await
        .assert_ok()
        .assert_json_count_at("seasons", 2)
        .assert_json_path("seasons.0.season_number", 2)
        .assert_json_path("seasons.1.season_number", 3)
        .assert_json_count_at("episodes.2", 1);

    let m3u = app.get(format!("/{uuid}/playlist.m3u")).await.assert_ok().text();

    assert!(m3u.contains("Only on Plex"), "{m3u}");
    assert_eq!(m3u.matches("#EXTINF").count(), 2, "{m3u}");
    Ok(())
}
