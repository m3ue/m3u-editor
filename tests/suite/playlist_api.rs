//! The token API's playlist routes: sync a playlist or EPG by its UUID, update a playlist's
//! source and queue its channel merge.

use app::jobs::{MergePlaylistChannels, ProcessEpgImport, ProcessPlaylistImport};
use app::models::{OutputUser, User};
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel_sanctum::HasApiTokens;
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

/// A personal access token of the user's, as the `Authorization` header.
async fn bearer(user: &User) -> laravel::Result<String> {
    let owner = OutputUser::query().find(user.id).await?.or_abort(404)?;
    let token = owner
        .create_token("api".to_owned())
        .abilities(vec!["*".to_owned()])
        .await?;
    Ok(format!("Bearer {}", token.plain_text_token))
}

async fn playlist(user: &User, name: &str, values: Values) -> laravel::Result<(i64, String)> {
    let uuid = laravel::str::uuid().to_string();
    let id = db::table("playlists")
        .insert_get_id(
            values
                .set("name", name)
                .set("uuid", uuid.clone())
                .set("user_id", user.id)
                .set("sync_interval", "0 0 * * *"),
            "id",
        )
        .await?;
    Ok((id, uuid))
}

#[laravel::test]
async fn a_playlist_or_epg_syncs_by_its_uuid(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>().only::<ProcessEpgImport>();
    let alice = user("alice@example.com").await?;
    let (news, uuid) = playlist(&alice, "News", Values::new().set("url", "https://example.com/list.m3u")).await?;

    app.get(format!("/playlist/{uuid}/sync?force=0"))
        .await
        .assert_ok()
        .assert_json(json!({ "message": "Playlist \"News\" is currently being synced..." }));
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == news && !job.force);

    app.get(format!("/playlist/{uuid}/sync?force=maybe"))
        .await
        .assert_status(422);
    app.get(format!("/playlist/{}/sync", laravel::str::uuid()))
        .await
        .assert_not_found()
        .assert_json(json!({ "Error": "Playlist Not Found" }));

    let epg_uuid = laravel::str::uuid().to_string();
    let guide: i64 = db::table("epgs")
        .insert_get_id(
            Values::new()
                .set("name", "Guide")
                .set("uuid", epg_uuid.clone())
                .set("user_id", alice.id),
            "id",
        )
        .await?;
    app.get(format!("/epg/{epg_uuid}/sync"))
        .await
        .assert_ok()
        .assert_json(json!({ "message": "EPG \"Guide\" is currently being synced..." }));
    queue.assert_pushed_where::<ProcessEpgImport>(|job| job.epg_id == guide && job.force);
    app.get("/epg/not-a-uuid/sync").await.assert_not_found();
    Ok(())
}

#[laravel::test]
async fn a_playlist_source_updates_with_a_token(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let token = bearer(&alice).await?;
    let (m3u, m3u_uuid) = playlist(
        &alice,
        "M3U",
        Values::new().set("url", "https://old.example.com/list.m3u"),
    )
    .await?;
    let (xtream, xtream_uuid) = playlist(
        &alice,
        "Xtream",
        Values::new()
            .set("source_type", "xtream")
            .set(
                "xtream_config",
                json!({"url": "https://old.example.com", "username": "a", "password": "b"}),
            )
            .set("xtream_fallback_urls", json!(["https://backup.example.com"])),
    )
    .await?;
    let (_, bobs_uuid) = playlist(&bob, "Bob's", Values::new().set("url", "https://bob.example.com")).await?;

    app.patch(format!("/playlist/{m3u_uuid}"))
        .header("Authorization", token.clone())
        .json(json!({ "url": "https://new.example.com/list.m3u/", "resync": true }))
        .await
        .assert_ok()
        .assert_json(json!({
            "success": true,
            "message": "Playlist updated successfully and resync dispatched",
            "data": {
                "uuid": m3u_uuid,
                "name": "M3U",
                "url": "https://new.example.com/list.m3u",
                "resync_dispatched": true,
            },
        }));
    let url: Option<String> = db::table("playlists").filter(col("id").eq(m3u)).value("url").await?;
    assert_eq!(url.as_deref(), Some("https://new.example.com/list.m3u"));
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == m3u && job.force);

    // Credentials are an Xtream playlist's only
    app.patch(format!("/playlist/{m3u_uuid}"))
        .header("Authorization", token.clone())
        .json(json!({ "url": "https://new.example.com/list.m3u", "username": "x" }))
        .await
        .assert_status(422);

    app.patch(format!("/playlist/{xtream_uuid}"))
        .header("Authorization", token.clone())
        .json(json!({ "url": "https://new.example.com", "password": "c" }))
        .await
        .assert_ok();
    let (config, fallbacks): (serde_json::Value, serde_json::Value) = db::table("playlists")
        .select(["xtream_config", "xtream_fallback_urls"])
        .filter(col("id").eq(xtream))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!(
        config,
        json!({"url": "https://new.example.com", "username": "a", "password": "c"})
    );
    assert_eq!(fallbacks, json!([]));

    app.patch(format!("/playlist/{xtream_uuid}"))
        .header("Authorization", token.clone())
        .json(json!({ "url": "not a url" }))
        .await
        .assert_status(422)
        .assert_json_path("errors.url", json!(["The url field must be a valid URL."]));
    app.patch(format!("/playlist/{bobs_uuid}"))
        .header("Authorization", token)
        .json(json!({ "url": "https://new.example.com" }))
        .await
        .assert_forbidden();
    Ok(())
}

/// GHSA-5wjc-mxfx-h27x: `file://` passed as a URL, so a sync read a file on the server.
#[laravel::test]
async fn a_playlist_source_takes_only_allowed_web_addresses(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user("alice@example.com").await?;
    let token = bearer(&alice).await?;
    let (id, uuid) = playlist(
        &alice,
        "M3U",
        Values::new().set("url", "https://old.example.com/list.m3u"),
    )
    .await?;

    for url in [
        "file://localhost/etc/passwd",
        "/etc/passwd",
        "ftp://example.com/list.m3u",
    ] {
        app.patch(format!("/playlist/{uuid}"))
            .header("Authorization", token.clone())
            .json(json!({ "url": url, "resync": true }))
            .await
            .assert_status(422);
    }
    let url: Option<String> = db::table("playlists").filter(col("id").eq(id)).value("url").await?;
    assert_eq!(url.as_deref(), Some("https://old.example.com/list.m3u"));
    queue.assert_not_pushed::<ProcessPlaylistImport>();

    // The form's allowed URLs apply too
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq("allowed_urls"))
        .delete()
        .await?;
    db::table("settings")
        .insert(
            Values::new()
                .set("group", "general")
                .set("name", "allowed_urls")
                .set("payload", json!(["https://*.example.com*"])),
        )
        .await?;
    for (url, status) in [
        ("https://other.test/list.m3u", 422),
        ("https://new.example.com/list.m3u", 200),
    ] {
        app.patch(format!("/playlist/{uuid}"))
            .header("Authorization", token.clone())
            .json(json!({ "url": url }))
            .await
            .assert_status(status);
    }
    Ok(())
}

#[laravel::test]
async fn a_playlist_merge_queues_with_its_overrides(app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MergePlaylistChannels>();
    let alice = user("alice@example.com").await?;
    let bob = user("bob@example.com").await?;
    let token = bearer(&alice).await?;
    let (backup, _) = playlist(&alice, "Backup", Values::new()).await?;
    let (bobs, _) = playlist(&bob, "Bob's", Values::new()).await?;
    let (main, uuid) = playlist(
        &alice,
        "Main",
        Values::new().set(
            "auto_merge_config",
            json!({ "failover_playlists": [{"playlist_failover_id": backup}], "check_resolution": true }),
        ),
    )
    .await?;

    app.post(format!("/playlist/{uuid}/merge-channels"))
        .header("Authorization", token.clone())
        .json(json!({ "by_resolution": false, "priority_attributes": ["codec", "bogus", "codec"], "merge_key": "tmdb_id" }))
        .await
        .assert_ok()
        .assert_json(json!({
            "success": true,
            "message": "Channel merge job has been queued",
            "data": {
                "playlist_uuid": uuid,
                "preferred_playlist_id": main,
                "failover_playlist_ids": [backup],
                "group_id": null,
                "check_resolution": false,
                "deactivate_failover_channels": false,
                "force_complete_remerge": false,
                "prefer_catchup_as_primary": false,
                "new_channels_only": true,
                "weighted_config_enabled": true,
                "fallback_name_matching_enabled": false,
                "merge_key": "tmdb_id",
            },
        }));
    queue.assert_pushed_where::<MergePlaylistChannels>(|job| {
        let merge = &job.merges[0];
        job.playlist_id == main
            && merge.content_type == "vod"
            && merge.playlists
                == vec![
                    json!({"playlist_failover_id": main}),
                    json!({"playlist_failover_id": backup}),
                ]
            && merge
                .weighted_config
                .as_ref()
                .is_some_and(|config| config["priority_attributes"] == json!(["codec"]))
    });

    // Another user's playlists are refused
    app.post(format!("/playlist/{uuid}/merge-channels"))
        .header("Authorization", token.clone())
        .json(json!({ "failover_playlists": [bobs] }))
        .await
        .assert_status(422)
        .assert_json_path("data.invalid_failover_playlist_ids", json!([bobs]));
    app.post(format!("/playlist/{uuid}/merge-channels"))
        .header("Authorization", token.clone())
        .json(json!({ "preferred_playlist_id": bobs }))
        .await
        .assert_status(422)
        .assert_json_path(
            "errors.preferred_playlist_id",
            json!(["The selected preferred playlist id is invalid."]),
        );
    app.post(format!("/playlist/{uuid}/merge-channels"))
        .header("Authorization", token)
        .json(json!({ "merge_key": "name" }))
        .await
        .assert_status(422);
    Ok(())
}
