//! Movies whose files can't be written, for their sync location (#1985) or a folder of their own
//! (#1987): the sync goes on with the others, and says so instead of reporting success.

use app::jobs::{CompleteSyncPhase, RefreshMediaServerLibrary, SyncSeriesStrm, SyncVodStrm};
use app::playlist::strm_finish::{self, Context, Kind};
use app::playlist::strm_sync::{SyncError, VodOptions, sync_vod};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

/// A playlist with a movie of each title: its owner, its id and theirs.
async fn library(titles: &[&str]) -> laravel::Result<(i64, i64, Vec<i64>)> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let mut movies = Vec::new();
    for title in titles {
        let id: i64 = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("name", title)
                    .set("title", title)
                    .set("url", format!("http://203.0.113.10/{title}.mp4"))
                    .set("is_vod", true)
                    .set("enabled", true)
                    .set("user_id", user_id)
                    .set("playlist_id", playlist_id),
                "id",
            )
            .await?;
        movies.push(id);
    }
    Ok((user_id, playlist_id, movies))
}

/// The titles and bodies of the notifications sent, oldest first.
async fn bell() -> laravel::Result<Vec<(String, String)>> {
    let rows: Vec<Value> = db::table("notifications")
        .order_by(col("created_at").asc())
        .pluck("data")
        .await?;
    Ok(rows
        .iter()
        .map(|data| {
            let data = data
                .as_str()
                .map_or_else(|| data.clone(), |text| json!(serde_json::from_str::<Value>(text).ok()));
            let text = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
            (text("title"), text("body"))
        })
        .collect())
}

async fn titles() -> laravel::Result<Vec<String>> {
    Ok(bell().await?.into_iter().map(|(title, _)| title).collect())
}

#[laravel::test]
async fn a_sync_location_that_cant_be_created_is_reported(_app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let _broadcast = laravel::broadcast::fake();
    let (user_id, playlist_id, movies) = library(&["First", "Second"]).await?;
    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    // A file where the folder should be
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "")?;
    let options: VodOptions = serde_json::from_value(json!({
        "playlist_id": playlist_id,
        "user_id": user_id,
        "global_setting_id": 1,
        "stream_file_settings": {"1": {
            "enabled": true,
            "sync_location": blocked.display().to_string(),
            "url_type": "original",
            "path_structure": [],
            "filename_metadata": [],
        }},
        "proxy_url_prefix": "http://203.0.113.10/",
    }))?;
    let context = Context::from_value(&json!({}));
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!((counts.total, counts.blocked.count), (2, 2));
    let failure = strm_finish::total_failure(Kind::Vod, &counts.errors, &counts.blocked);
    assert!(failure.is_some_and(|reason| reason.contains(&blocked.display().to_string())));

    // One movie has a location of its own that works, for an owner who may use file sync
    db::table("channels")
        .filter(col("id").eq(movies[0]))
        .update(Values::new().set("sync_location", root.join("other").display().to_string()))
        .await?;
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!(counts.blocked.count, 2);
    assert!(!root.join("other").exists());
    db::table("users")
        .filter(col("id").eq(user_id))
        .update(Values::new().set("permissions", json!(["use_stream_file_sync"])))
        .await?;
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!(counts.blocked.count, 1);
    assert_eq!(
        strm_finish::total_failure(Kind::Vod, &counts.errors, &counts.blocked),
        None
    );
    assert!(root.join("other/First.strm").is_file());
    strm_finish::completed(Kind::Vod, playlist_id, &[], &counts.blocked, &context).await?;
    assert_eq!(titles().await?, ["STRM File Sync Incomplete"]);
    db::table("notifications").delete().await?;

    std::fs::remove_file(&blocked)?;
    let counts = sync_vod(&options, &TimeZone::UTC).await?;
    assert_eq!(counts.blocked.count, 0);
    assert!(root.join("blocked/Second.strm").is_file());
    strm_finish::completed(Kind::Vod, playlist_id, &[], &counts.blocked, &context).await?;
    assert_eq!(titles().await?, ["STRM File Sync Completed"]);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[laravel::test]
async fn a_movie_folder_that_cant_be_created_doesnt_stop_the_others(_app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake().only::<app::jobs::RefreshMediaServerLibrary>();
    let _broadcast = laravel::broadcast::fake();
    let (user_id, playlist_id, _) = library(&["First", "Second", "Third"]).await?;
    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    // A file where a movie's folder should be
    std::fs::write(root.join("Second"), "")?;
    let job = || -> laravel::Result<SyncVodStrm> {
        Ok(SyncVodStrm {
            options: serde_json::from_value(json!({
                "playlist_id": playlist_id,
                "user_id": user_id,
                "global_setting_id": 1,
                "stream_file_settings": {"1": {
                    "enabled": true,
                    "sync_location": root.display().to_string(),
                    "url_type": "original",
                    "path_structure": ["title"],
                    "folder_metadata": [],
                    "filename_metadata": [],
                }},
                "proxy_url_prefix": "http://203.0.113.10/",
            }))?,
            timezone: None,
            context: json!({}),
        })
    };

    job()?.dispatch_sync().await?;
    assert!(root.join("First/First.strm").is_file());
    assert!(root.join("Third/Third.strm").is_file());
    let sent = bell().await?;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "STRM File Sync Incomplete");
    assert!(
        sent[0].1.starts_with("Files for 1 movie couldn't be written: Second ("),
        "{sent:?}"
    );
    db::table("notifications").delete().await?;

    std::fs::remove_file(root.join("Second"))?;
    job()?.dispatch_sync().await?;
    assert!(root.join("Second/Second.strm").is_file());
    assert_eq!(titles().await?, ["STRM File Sync Completed"]);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

/// A sync that fails altogether tells the owner, and one with series that failed isn't a success.
#[laravel::test]
async fn a_failed_sync_is_not_reported_as_completed(_app: Application) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let _broadcast = laravel::broadcast::fake();
    let (_, playlist_id, _) = library(&[]).await?;
    let context = Context::from_value(&json!({}));

    strm_finish::failed(Kind::Vod, playlist_id, "disk full", &context).await?;
    let sent = bell().await?;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "STRM File Sync Failed");
    assert!(sent[0].1.contains("disk full"));
    db::table("notifications").delete().await?;

    let errors = [SyncError {
        name: "Show".to_owned(),
        message: "disk full".to_owned(),
    }];
    strm_finish::completed(Kind::Series, playlist_id, &errors, &Default::default(), &context).await?;
    assert_eq!(titles().await?, ["Error sync .strm files for series \"Show\""]);
    Ok(())
}

/// A sync that wrote nothing fails its job (#1994), tells the owner once, and doesn't report the
/// files as synced.
#[laravel::test]
async fn a_sync_that_writes_nothing_fails_its_job(_app: Application) -> laravel::Result<()> {
    let queue = laravel::queue::fake()
        .only::<CompleteSyncPhase>()
        .only::<RefreshMediaServerLibrary>();
    let _broadcast = laravel::broadcast::fake();
    let (user_id, playlist_id, _) = library(&["First", "Second"]).await?;
    let root = std::env::temp_dir().join(laravel::str::uuid().to_string());
    std::fs::create_dir_all(&root)?;
    let blocked = root.join("blocked");
    std::fs::write(&blocked, "")?;
    // Files where the movies' folders should be
    std::fs::write(root.join("First"), "")?;
    std::fs::write(root.join("Second"), "")?;

    let integration_id: i64 = db::table("media_server_integrations")
        .insert_get_id(
            Values::new()
                .set("name", "Server")
                .set("type", "emby")
                .set("host", "203.0.113.20")
                .set("api_key", "key")
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let setting_id: i64 = db::table("stream_file_settings")
        .insert_get_id(
            Values::new()
                .set("name", "Movies")
                .set("type", "vod")
                .set("user_id", user_id)
                .set("refresh_media_server", true)
                .set("media_server_integration_id", integration_id),
            "id",
        )
        .await?;
    db::table("channels")
        .filter(col("playlist_id").eq(playlist_id))
        .update(Values::new().set("stream_file_setting_id", setting_id))
        .await?;

    let options = |location: &std::path::Path| {
        let setting = json!({
            "enabled": true,
            "sync_location": location.display().to_string(),
            "url_type": "original",
            "path_structure": ["title"],
            "folder_metadata": [],
            "filename_metadata": [],
        });
        json!({
            "playlist_id": playlist_id,
            "user_id": user_id,
            "global_setting_id": 1,
            "stream_file_settings": {"1": setting.clone(), (setting_id.to_string()): setting},
            "proxy_url_prefix": "http://203.0.113.10/",
        })
    };
    let context = json!({"sync_run_id": 1, "completion_phase": "vod_strm"});

    // The sync location can't be created, then no movie's folder can
    for (location, reason) in [(&blocked, "weren't written"), (&root, "couldn't be written")] {
        let job = SyncVodStrm {
            options: serde_json::from_value(options(location))?,
            timezone: None,
            context: context.clone(),
        };
        assert!(job.dispatch_sync().await.is_err());
        let sent = bell().await?;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "STRM File Sync Failed");
        assert!(sent[0].1.contains(&format!("Files for 2 movies {reason}")), "{sent:?}");
        db::table("notifications").delete().await?;
    }
    // The sync run still moves on, and no media server is refreshed
    assert_eq!(queue.pushed::<CompleteSyncPhase>().len(), 2);
    assert!(queue.pushed::<RefreshMediaServerLibrary>().is_empty());

    let series_id: i64 = db::table("series")
        .insert_get_id(
            Values::new()
                .set("name", "Show")
                .set("import_batch_no", "1")
                .set("enabled", true)
                .set("user_id", user_id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await?;
    let season_id: i64 = db::table("seasons")
        .insert_get_id(
            Values::new()
                .set("name", "Season 1")
                .set("import_batch_no", "1")
                .set("series_id", series_id)
                .set("user_id", user_id)
                .set("playlist_id", playlist_id),
            "id",
        )
        .await?;
    db::table("episodes")
        .insert(
            Values::new()
                .set("title", "Pilot")
                .set("import_batch_no", "1")
                .set("season", 1)
                .set("episode_num", 1)
                .set("enabled", true)
                .set("url", "http://203.0.113.10/pilot.mp4")
                .set("series_id", series_id)
                .set("season_id", season_id)
                .set("user_id", user_id)
                .set("playlist_id", playlist_id),
        )
        .await?;
    let job = SyncSeriesStrm {
        options: serde_json::from_value(options(&blocked))?,
        timezone: None,
        context: json!({}),
    };
    assert!(job.dispatch_sync().await.is_err());
    let sent = bell().await?;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "STRM File Sync Failed");
    assert!(sent[0].1.contains("Files for 1 series weren't written"), "{sent:?}");
    std::fs::remove_dir_all(root)?;
    Ok(())
}
