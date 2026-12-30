//! A media server sync's own steps (in place of the editor's `SyncMediaServer` and its
//! `MediaServerSynced` callback): the start (the playlist set up, the options the library sync
//! reads) and the finish (the statuses, the notifications and the follow-up jobs). The library
//! syncs themselves are `media_server_sync`'s.

use app::jobs::{MatchPlaylistMediaSources, RunFollowUps, StartMediaServerSync, SyncMediaServer};
use app::media::server_sync::{self, Options, Outcome, Stats};
use app::support::app_time;
use laravel::broadcast;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::Value;

struct Fixture {
    user_id: i64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret")
                // Local Media reads this server's folders for an admin only
                .set("is_admin", true),
            "id",
        )
        .await?;
    Ok(Fixture { user_id })
}

impl Fixture {
    async fn integration(&self, kind: &str, values: Values) -> laravel::Result<i64> {
        db::table("media_server_integrations")
            .insert_get_id(
                values
                    .set("name", "Home Server")
                    .set("type", kind)
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    async fn playlist(&self, values: Values) -> laravel::Result<i64> {
        db::table("playlists")
            .insert_get_id(
                values
                    .set("name", "Provider")
                    .set("uuid", laravel::str::uuid().to_string())
                    .set("user_id", self.user_id),
                "id",
            )
            .await
    }

    /// The bell's notifications for the owner, as `(title, body)`.
    async fn bell(&self) -> laravel::Result<Vec<(String, String)>> {
        db::table("notifications")
            .select([
                db::raw!("data::json->>'title'").alias("title"),
                db::raw!("data::json->>'body'").alias("body"),
            ])
            .filter(col("notifiable_id").eq(self.user_id))
            // Kept to the second, so two sent in one come by title
            .order_by(col("created_at").asc())
            .order_by("title")
            .get()
            .await
    }
}

/// The options the start queued the library sync with.
async fn started(integration_id: i64) -> laravel::Result<Options> {
    let timezone = app_time::timezone(None);
    Ok(server_sync::start(integration_id, "batch".into(), &timezone)
        .await?
        .expect("the sync started"))
}

fn outcome(stats: Stats) -> Outcome {
    Outcome {
        stats,
        target_deleted: false,
        error: None,
        enabled_changed: false,
        connected: false,
        unlisted: Vec::new(),
    }
}

async fn status(table: &str, id: i64) -> laravel::Result<String> {
    Ok(db::table(table)
        .filter(col("id").eq(id))
        .value::<String>("status")
        .await?
        .expect("the row"))
}

#[laravel::test]
async fn starts_a_jellyfin_sync_on_a_new_playlist(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncMediaServer>();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration(
            "jellyfin",
            Values::new()
                .set("host", "media.test")
                .set("port", 8096)
                .set("api_key", "token")
                .set("progress", 40)
                .set(
                    "available_libraries",
                    serde_json::json!([{"id": "lib-1", "type": "movies"}]),
                ),
        )
        .await?;

    StartMediaServerSync { integration_id }.dispatch_sync().await?;

    let (playlist_id, integration_status, progress): (Option<i64>, String, i32) =
        db::table("media_server_integrations")
            .select(["playlist_id", "status", "progress"])
            .filter(col("id").eq(integration_id))
            .first()
            .await?
            .expect("the integration");
    assert_eq!((integration_status.as_str(), progress), ("processing", 0));
    let playlist_id = playlist_id.expect("the integration's new playlist");
    let (url, source_type, playlist_status, id_channel_by, auto_sync): (String, String, String, String, bool) =
        db::table("playlists")
            .select(["url", "source_type", "status", "id_channel_by", "auto_sync"])
            .filter(col("id").eq(playlist_id))
            .first()
            .await?
            .expect("the playlist");
    assert_eq!(
        (
            url.as_str(),
            source_type.as_str(),
            playlist_status.as_str(),
            id_channel_by.as_str(),
            auto_sync
        ),
        ("http://media.test:8096", "jellyfin", "processing", "stream_id", false)
    );

    let pushed = queue.pushed::<SyncMediaServer>();
    assert_eq!(pushed.len(), 1);
    let options = &pushed[0].job().options;
    assert_eq!(
        (options.kind.as_str(), options.playlist_id, options.base_url.as_str()),
        ("jellyfin", playlist_id, "http://media.test:8096")
    );
    assert_eq!(options.request_timeout, 30);
    assert_eq!(options.headers.len(), 1);
    assert_eq!(options.headers[0].0, "Authorization");
    assert!(
        options.headers[0]
            .1
            .starts_with("MediaBrowser Token=\"token\", Client=\"m3u editor\"")
    );
    // No library selection and no managed publishing: the whole server
    assert_eq!(
        (&options.movie_library_ids, &options.series_library_ids),
        (&None, &None)
    );
    assert_eq!(options.batch_no.len(), 36);
    Ok(())
}

#[laravel::test]
async fn reads_a_plex_library_selection(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration(
            "plex",
            Values::new()
                .set("host", "plex.test")
                .set("port", 32400)
                .set("api_key", "plex-token")
                .set("selected_library_ids", serde_json::json!(["1", "3"]))
                .set(
                    "available_libraries",
                    serde_json::json!([
                        {"id": "1", "type": "movies"},
                        {"id": "2", "type": "tvshows"},
                        {"id": "3", "type": "mixed"},
                    ]),
                ),
        )
        .await?;

    let options = started(integration_id).await?;

    assert_eq!(options.headers, [("X-Plex-Token".to_owned(), "plex-token".to_owned())]);
    let libraries = options.plex_libraries.expect("the selected sections");
    assert_eq!(
        (libraries.movies, libraries.tvshows),
        (vec!["1".to_owned(), "3".to_owned()], vec!["3".to_owned()])
    );
    assert_eq!(options.movie_library_ids, Some(vec!["1".to_owned(), "3".to_owned()]));
    assert_eq!(options.series_library_ids, Some(vec!["3".to_owned()]));
    Ok(())
}

#[laravel::test]
async fn skips_a_disabled_integration(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncMediaServer>();
    let fixture = fixture().await?;
    let integration_id = fixture.integration("emby", Values::new().set("enabled", false)).await?;

    StartMediaServerSync { integration_id }.dispatch_sync().await?;

    assert_eq!(status("media_server_integrations", integration_id).await?, "idle");
    queue.assert_not_pushed::<SyncMediaServer>();
    Ok(())
}

#[laravel::test]
async fn fails_an_unsupported_integration(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncMediaServer>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture.integration("radio", Values::new()).await?;

    StartMediaServerSync { integration_id }.dispatch_sync().await?;

    let (playlist_id, sync_stats): (i64, Value) = db::table("media_server_integrations")
        .select(["playlist_id", "sync_stats"])
        .filter(col("id").eq(integration_id))
        .first()
        .await?
        .expect("the integration");
    assert_eq!(status("media_server_integrations", integration_id).await?, "failed");
    assert_eq!(
        sync_stats["errors"],
        serde_json::json!(["Unsupported media server type: radio"])
    );
    let errors: String = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("errors")
        .await?
        .expect("the playlist's errors");
    assert_eq!(status("playlists", playlist_id).await?, "failed");
    assert_eq!(errors, "Unsupported media server type: radio");
    assert_eq!(
        fixture.bell().await?,
        [(
            "Media Server Sync Failed".to_owned(),
            "Failed to sync Home Server: Unsupported media server type: radio".to_owned()
        )]
    );
    queue.assert_not_pushed::<SyncMediaServer>();
    Ok(())
}

#[laravel::test]
async fn completes_a_sync_and_rematches_provider_playlists(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MatchPlaylistMediaSources>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration("emby", Values::new().set("host", "emby.test").set("api_key", "key"))
        .await?;
    let options = started(integration_id).await?;
    let provider = fixture
        .playlist(Values::new().set("prefer_media_server_sources", true))
        .await?;
    fixture.playlist(Values::new()).await?;
    db::table("playlists")
        .filter(col("id").eq(options.playlist_id))
        .update(Values::new().set("prefer_media_server_sources", true))
        .await?;

    let result = outcome(Stats {
        movies_synced: 12,
        series_synced: 3,
        ..Stats::default()
    });
    server_sync::finish(&options, &result, &app_time::timezone(None)).await?;

    let (progress, sync_stats, last_synced): (i32, Value, bool) = db::table("media_server_integrations")
        .select([
            db::raw!("progress").alias("progress"),
            db::raw!("sync_stats").alias("sync_stats"),
            db::raw!("last_synced_at is not null").alias("last_synced"),
        ])
        .filter(col("id").eq(integration_id))
        .first()
        .await?
        .expect("the integration");
    assert_eq!(status("media_server_integrations", integration_id).await?, "completed");
    assert_eq!(
        (progress, sync_stats["movies_synced"].clone(), last_synced),
        (100, serde_json::json!(12), true)
    );
    assert_eq!(status("playlists", options.playlist_id).await?, "completed");
    assert_eq!(
        fixture.bell().await?,
        [(
            "Media Server Sync Complete".to_owned(),
            "Synced 12 movies and 3 series from Home Server".to_owned()
        )]
    );

    // Only the provider playlist that prefers media server sources, never the integration's own
    let matched: Vec<i64> = queue
        .pushed::<MatchPlaylistMediaSources>()
        .iter()
        .map(|pushed| pushed.job().playlist_id)
        .collect();
    assert_eq!(matched, [provider]);
    Ok(())
}

#[laravel::test]
async fn warns_of_folders_the_sync_could_not_read(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration("webdav", Values::new().set("host", "media.test"))
        .await?;
    let options = started(integration_id).await?;

    server_sync::finish(
        &options,
        &Outcome {
            unlisted: vec!["Folder '/Films' couldn't be listed: HTTP 500".to_owned()],
            ..outcome(Stats::default())
        },
        &app_time::timezone(None),
    )
    .await?;

    assert_eq!(
        fixture.bell().await?[0].1,
        "Synced 0 movies and 0 series from Home Server. Warning: some folders couldn't be read, so nothing of their type was removed. Folder '/Films' couldn't be listed: HTTP 500"
    );
    Ok(())
}

#[laravel::test]
async fn fails_a_sync_that_reported_an_error(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration("emby", Values::new().set("host", "emby.test").set("api_key", "key"))
        .await?;
    let options = started(integration_id).await?;

    let mut result = outcome(Stats {
        errors: vec!["Library listing failed".into()],
        ..Stats::default()
    });
    result.error = Some("Library listing failed".into());
    server_sync::finish(&options, &result, &app_time::timezone(None)).await?;

    assert_eq!(status("media_server_integrations", integration_id).await?, "failed");
    assert_eq!(status("playlists", options.playlist_id).await?, "failed");
    assert_eq!(
        fixture.bell().await?,
        [(
            "Media Server Sync Failed".to_owned(),
            "Failed to sync Home Server: Library listing failed".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn warns_of_a_flat_local_tv_folder_without_tmdb(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<MatchPlaylistMediaSources>();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let folder = std::env::temp_dir().join(format!("m3ue-flat-tv-{}", laravel::str::uuid()));
    std::fs::create_dir_all(&folder)?;
    for name in ["b.mkv", "a.mp4", "notes.txt"] {
        std::fs::write(folder.join(name), b"")?;
    }
    let path = folder.to_string_lossy().into_owned();
    let integration_id = fixture
        .integration(
            "local",
            Values::new().set(
                "local_media_paths",
                serde_json::json!([{"path": path, "name": "TV", "type": "tvshows"}]),
            ),
        )
        .await?;
    let options = started(integration_id).await?;
    let provider = fixture
        .playlist(Values::new().set("prefer_media_server_sources", true))
        .await?;

    server_sync::finish(
        &options,
        &outcome(Stats {
            movies_synced: 2,
            ..Stats::default()
        }),
        &app_time::timezone(None),
    )
    .await?;
    std::fs::remove_dir_all(&folder)?;

    assert_eq!(
        fixture.bell().await?,
        [
            (
                "Media Server Sync Complete".to_owned(),
                format!(
                    "Synced 2 movies and 0 series from Home Server. Warning: Path '{path}' contains 2 video file(s) directly (e.g., a.mp4, b.mkv) but no series folders. Please organize files into: Series Name/Season X/episode.mkv"
                )
            ),
            (
                "Metadata Lookup Skipped".to_owned(),
                "TMDB API key is not configured. Add your API key in Settings to enable automatic metadata lookup for local media.".to_owned()
            ),
        ]
    );
    let matched: Vec<i64> = queue
        .pushed::<MatchPlaylistMediaSources>()
        .iter()
        .map(|pushed| pushed.job().playlist_id)
        .collect();
    assert_eq!(matched, [provider]);
    Ok(())
}

#[laravel::test]
async fn reports_a_failed_job(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration(
            "emby",
            Values::new()
                .set("status", "processing")
                .set("progress", 50)
                .set("movie_progress", 100),
        )
        .await?;

    server_sync::job_failed(integration_id, "worker lost", &app_time::timezone(None)).await?;

    let (progress, movie_progress): (i32, i32) = db::table("media_server_integrations")
        .select(["progress", "movie_progress"])
        .filter(col("id").eq(integration_id))
        .first()
        .await?
        .expect("the integration");
    assert_eq!(status("media_server_integrations", integration_id).await?, "failed");
    assert_eq!((progress, movie_progress), (0, 0));
    assert_eq!(
        fixture.bell().await?,
        [(
            "Media Server Sync Failed".to_owned(),
            "Sync job for Home Server failed unexpectedly: worker lost".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn reads_aiostreams_and_local_settings(_app: Application) -> laravel::Result<()> {
    let fixture = fixture().await?;
    let aiostreams = fixture
        .integration(
            "aiostreams",
            Values::new()
                .set("manifest_url", "https://aio.example/stremio/token/manifest.json")
                .set("aiostreams_enable_all_catalogs", false)
                .set("aiostreams_selected_catalog_ids", serde_json::json!(["top_movie"])),
        )
        .await?;
    let local = fixture
        .integration(
            "local",
            Values::new()
                .set(
                    "local_media_paths",
                    serde_json::json!([{"path": "/media/films", "name": "Films", "type": "movies"}]),
                )
                .set("video_extensions", serde_json::json!(["mkv"]))
                .set("scan_recursive", false),
        )
        .await?;

    let options = started(aiostreams).await?;
    let manifest = options.aiostreams.expect("the manifest settings");
    assert_eq!(
        (
            manifest.manifest_url.as_deref(),
            manifest.enable_all_catalogs,
            manifest.selected_catalog_ids,
            manifest.rate_limit
        ),
        (
            Some("https://aio.example/stremio/token/manifest.json"),
            false,
            vec![serde_json::json!("top_movie")],
            20
        )
    );

    let options = started(local).await?;
    assert!(options.uses_local_path_config);
    let library = options.library.expect("the library settings");
    assert_eq!(
        (
            library.paths.len(),
            library.paths[0].path.as_str(),
            library.paths[0].name.as_deref()
        ),
        (1, "/media/films", Some("Films"))
    );
    assert_eq!(
        (
            library.video_extensions,
            library.scan_recursive,
            library.webdav.is_none()
        ),
        (vec!["mkv".to_owned()], false, true)
    );
    Ok(())
}

fn app_with_sync_timeout() -> Application {
    app::testing::configure()
        .with_env("MEDIA_SERVER_SYNC_TIMEOUT", "3600")
        .create()
}

#[laravel::test(app = app_with_sync_timeout)]
async fn queues_the_sync_with_the_configured_timeout(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<SyncMediaServer>();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration("emby", Values::new().set("host", "emby.test").set("api_key", "key"))
        .await?;

    StartMediaServerSync { integration_id }.dispatch_sync().await?;

    assert_eq!(queue.pushed::<SyncMediaServer>()[0].job().timeout, Some(3600));
    Ok(())
}

#[laravel::test]
async fn leaves_a_connected_or_deleted_sync_alone(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
    let integration_id = fixture
        .integration("emby", Values::new().set("host", "emby.test").set("api_key", "key"))
        .await?;
    let options = started(integration_id).await?;
    let timezone = app_time::timezone(None);

    // AIOStreams: the worker finished it once it connected
    let mut connected = outcome(Stats::default());
    connected.connected = true;
    server_sync::finish(&options, &connected, &timezone).await?;
    // The worker found the integration or its playlist deleted mid-sync
    let mut deleted = outcome(Stats::default());
    deleted.target_deleted = true;
    deleted.error = Some("gone".into());
    server_sync::finish(&options, &deleted, &timezone).await?;

    assert_eq!(status("media_server_integrations", integration_id).await?, "processing");
    assert!(fixture.bell().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn queues_a_tmdb_lookup_followed_by_the_matching(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcasts = broadcast::fake();
    let fixture = fixture().await?;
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
    let integration_id = fixture
        .integration("local", Values::new().set("auto_fetch_metadata", true))
        .await?;
    let options = started(integration_id).await?;
    let provider = fixture
        .playlist(Values::new().set("prefer_media_server_sources", true))
        .await?;

    let mut result = outcome(Stats {
        movies_synced: 3,
        ..Stats::default()
    });
    result.enabled_changed = true;
    server_sync::finish(&options, &result, &app_time::timezone(None)).await?;

    let pushed = queue.pushed::<RunFollowUps>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(
        serde_json::to_value(&pushed[0].job().steps)?,
        serde_json::json!([
            {
                "step": "tmdb_lookup",
                "vod_playlist_id": options.playlist_id,
                "series_playlist_id": null,
                "all_vod_playlists": false,
                "all_series_playlists": false,
                "vod_channel_ids": null,
                "series_ids": null,
                "vod_group_ids": null,
                "series_category_ids": null,
                "overwrite_existing": false,
                "lookup_scope": "enabled",
                "user_id": fixture.user_id,
                "send_completion_notification": true,
                "backfill_enrichment": false,
            },
            {"step": "match_sources", "playlist_id": provider},
        ])
    );
    // The lookup carries the matching, so none runs now
    queue.assert_not_pushed::<MatchPlaylistMediaSources>();
    Ok(())
}
