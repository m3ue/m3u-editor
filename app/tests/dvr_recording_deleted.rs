//! What deleting a recording takes with it (`DvrRecording`'s `deleting` hook): its file and
//! comskip sidecars on the setting's disk, the VOD channel and episode made from it, the series
//! or season the episode leaves empty, and the library directories left empty.

use app::dvr::files::{self, Deleted};
use laravel::db::{self, Values};
use laravel::storage;
use laravel::testing::prelude::*;

/// A user and a playlist of theirs, which the rows below belong to.
async fn owner() -> laravel::Result<(i64, i64)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "dvr")
                .set("email", "dvr@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "DVR")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    Ok((user_id, playlist_id))
}

async fn dvr_setting(user_id: i64) -> laravel::Result<i64> {
    db::table("dvr_settings")
        .insert_get_id(Values::new().set("user_id", user_id).set("storage_disk", "dvr"), "id")
        .await
}

async fn series(user_id: i64, playlist_id: i64, name: &str) -> laravel::Result<i64> {
    db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", name)
                .set("import_batch_no", "dvr")
                .set("user_id", user_id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await
}

async fn season(user_id: i64, playlist_id: i64, series_id: i64, number: i32) -> laravel::Result<i64> {
    db::table("seasons")
        .insert_get_id(
            Values::new()
                .set("name", format!("Season {number}"))
                .set("season_number", number)
                .set("import_batch_no", "dvr")
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("series_id", series_id),
            "id",
        )
        .await
}

async fn episode(user_id: i64, playlist_id: i64, series_id: i64, season_id: i64) -> laravel::Result<i64> {
    db::table("episodes")
        .insert_get_id(
            Values::new()
                .set("import_batch_no", "dvr")
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("series_id", series_id)
                .set("season_id", season_id),
            "id",
        )
        .await
}

fn deleted(setting_id: i64, file_path: Option<&str>) -> Deleted {
    Deleted {
        recording_id: 999_999,
        dvr_setting_id: setting_id,
        file_path: file_path.map(str::to_string),
        vod_channel_id: None,
        vod_episode_id: None,
    }
}

#[laravel::test]
async fn deletes_the_file_its_sidecars_and_the_emptied_series(app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let (user_id, playlist_id) = owner().await?;
    let setting_id = dvr_setting(user_id).await?;
    let series_id = series(user_id, playlist_id, "Show").await?;
    let season_id = season(user_id, playlist_id, series_id, 1).await?;
    let episode_id = episode(user_id, playlist_id, series_id, season_id).await?;
    let (name, slug) = (r#"{"en":"Show"}"#, r#"{"en":"show"}"#);
    let tag_id: i64 = db::table("tags")
        .insert_get_id(
            Values::new()
                .set("name", db::raw!("{name}::json"))
                .set("slug", db::raw!("{slug}::json")),
            "id",
        )
        .await?;
    db::table("taggables")
        .insert(
            Values::new()
                .set("tag_id", tag_id)
                .set("taggable_type", "App\\Models\\Series")
                .set("taggable_id", series_id),
        )
        .await?;
    disk.put("library/Show/episode.mkv", "video").await?;
    disk.put("library/Show/episode.edl", "edl").await?;
    disk.put("library/Show/episode.logo.txt", "logo").await?;
    disk.put("library/Other/kept.mkv", "video").await?;

    files::cleanup(&Deleted {
        vod_episode_id: Some(episode_id),
        ..deleted(setting_id, Some("library/Show/episode.mkv"))
    })
    .await?;

    disk.assert_missing("library/Show/episode.mkv").await;
    disk.assert_missing("library/Show/episode.edl").await;
    disk.assert_missing("library/Show/episode.logo.txt").await;
    assert!(!disk.directory_exists("library/Show").await?);
    assert!(disk.directory_exists("library").await?);
    disk.assert_exists("library/Other/kept.mkv").await;
    app.assert_database_missing("episodes", json!({ "id": episode_id }))
        .await;
    app.assert_database_missing("series", json!({ "id": series_id })).await;
    app.assert_database_missing("seasons", json!({ "id": season_id })).await;
    app.assert_database_missing("taggables", json!({ "taggable_id": series_id, "tag_id": tag_id }))
        .await;

    Ok(())
}

#[laravel::test]
async fn prunes_only_the_season_its_episode_emptied(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("dvr")?;
    let (user_id, playlist_id) = owner().await?;
    let setting_id = dvr_setting(user_id).await?;
    let series_id = series(user_id, playlist_id, "Seasons").await?;
    let first = season(user_id, playlist_id, series_id, 1).await?;
    let second = season(user_id, playlist_id, series_id, 2).await?;
    let recorded = episode(user_id, playlist_id, series_id, first).await?;
    let other = episode(user_id, playlist_id, series_id, second).await?;

    files::cleanup(&Deleted {
        vod_episode_id: Some(recorded),
        ..deleted(setting_id, None)
    })
    .await?;

    app.assert_database_missing("episodes", json!({ "id": recorded })).await;
    app.assert_database_missing("seasons", json!({ "id": first })).await;
    app.assert_database_has("seasons", json!({ "id": second })).await;
    app.assert_database_has("episodes", json!({ "id": other })).await;
    app.assert_database_has("series", json!({ "id": series_id })).await;

    Ok(())
}

#[laravel::test]
async fn deletes_the_vod_channel_with_its_failover_clones(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("dvr")?;
    let (user_id, playlist_id) = owner().await?;
    let setting_id = dvr_setting(user_id).await?;
    let integration_id: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "AIOStreams")
                .set("type", "aiostreams")
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let channel = |clone: bool| {
        db::table("channels").insert_get_id(
            Values::new()
                .set("user_id", user_id)
                .set("playlist_id", playlist_id)
                .set("is_custom", true)
                .set("aio_integration_id", integration_id)
                .set("is_aio_failover_clone", clone),
            "id",
        )
    };
    let vod_channel: i64 = channel(false).await?;
    let clone: i64 = channel(true).await?;
    db::table("channel_failovers")
        .insert(
            Values::new()
                .set("user_id", user_id)
                .set("channel_id", vod_channel)
                .set("channel_failover_id", clone),
        )
        .await?;

    files::cleanup(&Deleted {
        vod_channel_id: Some(vod_channel),
        ..deleted(setting_id, None)
    })
    .await?;

    app.assert_database_missing("channels", json!({ "id": vod_channel }))
        .await;
    app.assert_database_missing("channels", json!({ "id": clone })).await;

    Ok(())
}

#[laravel::test]
async fn keeps_a_file_another_recording_still_points_at(_app: Application) -> laravel::Result<()> {
    let disk = storage::fake("dvr")?;
    let (user_id, _) = owner().await?;
    let setting_id = dvr_setting(user_id).await?;
    db::table("dvr_recordings")
        .insert(
            Values::new()
                .set("uuid", laravel::str::uuid())
                .set("user_id", user_id)
                .set("dvr_setting_id", setting_id)
                .set("title", "Shared")
                .set("status", "completed")
                .set("file_path", "library/Shared/file.mkv")
                .set("scheduled_start", laravel::now().timestamp())
                .set("scheduled_end", laravel::now().timestamp()),
        )
        .await?;
    disk.put("library/Shared/file.mkv", "video").await?;

    files::cleanup(&deleted(setting_id, Some("library/Shared/file.mkv"))).await?;

    disk.assert_exists("library/Shared/file.mkv").await;

    Ok(())
}
