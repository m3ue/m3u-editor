//! VOD and series metadata runs outside the sync pipeline (in place of the editor's
//! `ProcessVodChannels`, `ProcessVodChannelsComplete`, `ProcessM3uImportSeries`,
//! `ProcessM3uImportSeriesEpisodes`, `CheckSeriesImportProgress` and their callbacks): the
//! starts, the finishes and the follow-ups (TMDB lookup, find & replace, STRM sync) they chain.
//! The fetches themselves are `metadata_fetch`'s.

use app::jobs::{FetchSeriesMetadata, FetchTmdbIds, FetchVodMetadata, SyncSeriesStrm, SyncVodStrm, series_synced};
use app::media::series_sync::{self, Request};
use app::media::{series_metadata, vod_metadata, vod_sync};
use app::models::Playlist;
use app::playlist::xtream_account::SeriesOutcome;
use laravel::broadcast;
use laravel::db::{self, Json, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

struct Fixture {
    user_id: i64,
    /// The next movie's provider stream id (unique per playlist).
    source_ids: std::sync::atomic::AtomicI64,
}

async fn fixture() -> laravel::Result<Fixture> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", "owner@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    Ok(Fixture {
        user_id,
        source_ids: std::sync::atomic::AtomicI64::new(1),
    })
}

impl Fixture {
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

    /// An Xtream playlist with an account.
    async fn xtream_playlist(&self) -> laravel::Result<i64> {
        self.playlist(Values::new().set("xtream", true).set(
            "xtream_config",
            Json(json!({"url": "http://provider.test", "username": "user", "password": "pass"})),
        ))
        .await
    }

    async fn movie(&self, playlist_id: i64, values: Values) -> laravel::Result<i64> {
        db::table("channels")
            .insert_get_id(
                values
                    .set("name", "Movie")
                    .set("title", "Movie")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id)
                    .set("is_vod", true)
                    .set(
                        "source_id",
                        self.source_ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                    ),
                "id",
            )
            .await
    }

    async fn series(&self, playlist_id: i64, name: &str, enabled: bool) -> laravel::Result<i64> {
        db::table("series")
            .insert_get_id(
                Values::new()
                    .set("name", name)
                    .set("import_batch_no", "batch")
                    .set("user_id", self.user_id)
                    .set("playlist_id", playlist_id)
                    .set("enabled", enabled),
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

async fn setting(name: &str, value: Value) -> laravel::Result<()> {
    db::table("settings")
        .filter(col("group").eq("general") & col("name").eq(name))
        .delete()
        .await?;
    db::table("settings")
        .upsert(
            vec![
                Values::new()
                    .set("group", "general")
                    .set("name", name)
                    .set("payload", Json(value)),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

/// TMDB configured, with lookups after imports.
async fn tmdb_on_import(with_key: bool) -> laravel::Result<()> {
    setting("tmdb_auto_lookup_on_import", json!(true)).await?;
    if with_key {
        setting("tmdb_api_key", json!("key")).await?;
    }
    Ok(())
}

async fn playlist(id: i64) -> laravel::Result<Playlist> {
    Ok(Playlist::query()
        .filter(Playlist::id.eq(id))
        .first()
        .await?
        .expect("the playlist"))
}

fn vod_outcome(attempted: u64, failed: u64) -> vod_metadata::Outcome {
    vod_metadata::Outcome {
        attempted,
        failed,
        total_chunks: 1,
        ..vod_metadata::Outcome::default()
    }
}

#[laravel::test]
async fn a_vod_playlist_fetches_its_due_movies_in_chunks(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let mut due = Vec::new();
    for _ in 0..102 {
        due.push(fixture.movie(playlist_id, Values::new().set("enabled", true)).await?);
    }
    let fetched = fixture
        .movie(
            playlist_id,
            Values::new()
                .set("enabled", true)
                .set("last_metadata_fetch", "2026-01-01 00:00:00"),
        )
        .await?;
    fixture.movie(playlist_id, Values::new().set("enabled", false)).await?;

    vod_sync::process_playlist(&playlist(playlist_id).await?, None, false, None).await?;
    let pushed = queue.pushed::<FetchVodMetadata>();
    assert_eq!(pushed.len(), 1);
    let chunks = &pushed[0].job().options.chunks;
    assert_eq!(chunks.iter().map(Vec::len).collect::<Vec<_>>(), [100, 2]);
    assert_eq!(chunks.concat(), due);
    assert!(!pushed[0].job().options.refresh);
    assert_eq!(pushed[0].job().context, json!({"sync_run_id": null}));
    assert_eq!(playlist(playlist_id).await?.status, "processing");
    assert_eq!(
        fixture.bell().await?,
        [(
            "VOD Sync Started".to_owned(),
            "Processing 102 VOD channels for playlist: Provider. This may take a while.".to_owned()
        )]
    );

    // Forced, the fetched movie is fetched again
    vod_sync::process_playlist(&playlist(playlist_id).await?, None, true, None).await?;
    let pushed = queue.pushed::<FetchVodMetadata>();
    let forced = pushed[1].job();
    assert!(forced.options.refresh);
    assert!(forced.options.chunks.concat().contains(&fetched));
    assert_eq!(forced.options.chunks.concat().len(), 103);
    Ok(())
}

#[laravel::test]
async fn a_vod_playlist_with_nothing_due_completes(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let _broadcast = broadcast::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    vod_sync::process_playlist(&playlist(playlist_id).await?, None, false, None).await?;
    queue.assert_not_pushed::<FetchVodMetadata>();
    let playlist = playlist(playlist_id).await?;
    assert_eq!(playlist.status, "completed");
    assert_eq!(playlist.vod_progress, 100.0);
    assert_eq!(
        fixture.bell().await?,
        [(
            "VOD Sync Completed".to_owned(),
            "VOD sync completed successfully for playlist \"Provider\".".to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn a_vod_run_whose_every_fetch_failed_keeps_an_error(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    vod_sync::fetched(playlist_id, &json!({"sync_run_id": null}), Ok(&vod_outcome(3, 3))).await?;
    let playlist = playlist(playlist_id).await?;
    assert_eq!(playlist.status, "completed");
    assert_eq!(
        playlist.errors.as_deref(),
        Some("VOD metadata sync completed, but all 3 attempted channel(s) failed to fetch metadata from the provider.")
    );
    assert_eq!(
        fixture.bell().await?,
        [(
            "VOD sync completed with errors on \"Provider\"".to_owned(),
            "All 3 attempted VOD metadata fetch(es) failed. Previously fetched metadata was kept; nothing new was retrieved."
                .to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn a_vod_run_with_some_failed_fetches_warns(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    vod_sync::fetched(playlist_id, &json!({"sync_run_id": null}), Ok(&vod_outcome(3, 1))).await?;
    assert_eq!(playlist(playlist_id).await?.errors, None);
    assert_eq!(
        fixture.bell().await?,
        [(
            "VOD sync completed with errors on \"Provider\"".to_owned(),
            "1 of 3 VOD metadata fetch(es) failed. Successful channels were kept; failed ones will be retried on the next sync."
                .to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn a_finished_vod_run_looks_up_tmdb_then_runs_the_rules_and_strm_sync(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    tmdb_on_import(true).await?;
    let playlist_id = fixture
        .playlist(Values::new().set("auto_sync_vod_stream_files", true))
        .await?;
    fixture.movie(playlist_id, Values::new().set("enabled", true)).await?;

    vod_sync::fetched(playlist_id, &json!({"sync_run_id": null}), Ok(&vod_outcome(1, 0))).await?;
    let pushed = queue.pushed::<FetchTmdbIds>();
    assert_eq!(pushed.len(), 1);
    let context = &pushed[0].job().context;
    assert_eq!(context["send_completion_notification"], json!(false));
    assert_eq!(context["user_id"], json!(fixture.user_id));
    assert_eq!(
        context["then"],
        json!([
            {"step": "find_replace", "playlist_id": playlist_id},
            {
                "step": "vod_strm",
                "ids": null,
                "playlist_id": playlist_id,
                "all_playlists": false,
                "user_id": null,
                "notify": true,
            },
        ])
    );
    // The STRM sync waits for the lookup
    queue.assert_not_pushed::<SyncVodStrm>();
    Ok(())
}

#[laravel::test]
async fn a_tmdb_lookup_without_a_key_says_so_and_the_strm_sync_still_runs(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    tmdb_on_import(false).await?;
    let playlist_id = fixture
        .playlist(Values::new().set("auto_sync_vod_stream_files", true))
        .await?;

    vod_sync::fetched(playlist_id, &json!({"sync_run_id": null}), Ok(&vod_outcome(1, 0))).await?;
    queue.assert_not_pushed::<FetchTmdbIds>();
    let pushed = queue.pushed::<SyncVodStrm>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().options.channel_ids, None);
    assert_eq!(pushed[0].job().context["notify"], json!(true));
    // Sorted, since the second may turn between the two
    let mut titles: Vec<String> = fixture.bell().await?.into_iter().map(|(title, _)| title).collect();
    titles.sort();
    assert_eq!(titles, ["TMDB Metadata Fetch Failed", "VOD Sync Completed"]);
    Ok(())
}

#[laravel::test]
async fn fetched_vod_items_look_up_their_enabled_channels_and_toast(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    tmdb_on_import(true).await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let enabled = fixture.movie(playlist_id, Values::new().set("enabled", true)).await?;
    let disabled = fixture.movie(playlist_id, Values::new().set("enabled", false)).await?;

    let outcome = vod_metadata::Outcome {
        succeeded_ids: Some(vec![enabled, disabled]),
        ..vod_outcome(2, 0)
    };
    let context = json!({
        "sync_run_id": null,
        "items": true,
        "notify_user_id": fixture.user_id,
        "channel_ids": [enabled, disabled],
    });
    vod_sync::fetched(playlist_id, &context, Ok(&outcome)).await?;
    let pushed = queue.pushed::<FetchTmdbIds>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().context["then"], json!([]));
    assert_eq!(
        fixture.bell().await?,
        [(
            "VOD Channels Processed".to_owned(),
            "Processed VOD data for 2 channels.".to_owned()
        )]
    );
    // Named channels don't finish the playlist
    assert_ne!(playlist(playlist_id).await?.status, "completed");
    Ok(())
}

#[laravel::test]
async fn a_fetched_vod_item_toasts_its_name_or_the_rate_limit(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let channel = fixture.movie(playlist_id, Values::new().set("enabled", true)).await?;
    let context = json!({
        "sync_run_id": null,
        "items": true,
        "notify_user_id": fixture.user_id,
        "channel_ids": [channel],
    });

    let succeeded = vod_metadata::Outcome {
        succeeded_ids: Some(vec![channel]),
        ..vod_outcome(1, 0)
    };
    vod_sync::fetched(playlist_id, &context, Ok(&succeeded)).await?;
    let rate_limited = vod_metadata::Outcome {
        failed_chunks: 1,
        ..vod_outcome(1, 1)
    };
    vod_sync::fetched(playlist_id, &context, Ok(&rate_limited)).await?;
    assert_eq!(
        fixture.bell().await?,
        [
            (
                "VOD Channel Processed".to_owned(),
                "Successfully processed VOD data for channel: Movie".to_owned()
            ),
            (
                "VOD Processing Error".to_owned(),
                "Failed to process VOD data for channel: Movie. Error: Xtream account rate limited.".to_owned()
            ),
        ]
    );
    Ok(())
}

#[laravel::test]
async fn named_vod_channels_are_fetched_per_xtream_playlist(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let xtream = fixture.xtream_playlist().await?;
    let m3u = fixture.playlist(Values::new()).await?;
    let first = fixture.movie(xtream, Values::new().set("enabled", true)).await?;
    let second = fixture.movie(xtream, Values::new().set("enabled", false)).await?;
    let skipped = fixture.movie(m3u, Values::new().set("enabled", true)).await?;

    vod_sync::process_named(&[second, skipped, first], true, None).await?;
    let pushed = queue.pushed::<FetchVodMetadata>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(job.options.playlist_id, xtream);
    assert_eq!(job.options.chunks, [vec![first, second]]);
    assert!(job.options.items && job.options.refresh);
    assert_eq!(job.context["channel_ids"], json!([first, second]));
    assert_eq!(job.context["notify_user_id"], json!(fixture.user_id));
    Ok(())
}

#[laravel::test]
async fn a_series_playlist_with_nothing_eligible_completes(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    fixture.series(playlist_id, "Disabled", false).await?;

    let request = Request {
        user_id: Some(fixture.user_id),
        ..Request::default()
    };
    series_sync::fetch_playlist(&playlist(playlist_id).await?, None, &request, None).await?;
    queue.assert_not_pushed::<FetchSeriesMetadata>();
    let playlist = playlist(playlist_id).await?;
    assert_eq!(playlist.status, "completed");
    assert_eq!(playlist.series_progress, 100.0);
    Ok(())
}

#[laravel::test]
async fn a_series_playlist_fetches_its_eligible_series(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    fixture.series(playlist_id, "Show", true).await?;

    series_sync::process_playlist(&playlist(playlist_id).await?, None, false, None).await?;
    let pushed = queue.pushed::<FetchSeriesMetadata>();
    assert_eq!(pushed.len(), 1);
    let job = pushed[0].job();
    assert_eq!(job.options.total, 1);
    assert!(!job.options.abort_on_failure);
    assert!(!job.options.refresh);
    assert_eq!(job.context["sync_run_id"], Value::Null);
    assert_eq!(job.context["notify"], json!(true));
    // The playlist's own STRM setting
    assert_eq!(job.context["sync_stream_files"], json!(false));
    assert_eq!(playlist(playlist_id).await?.status, "processing");
    assert_eq!(
        fixture.bell().await?,
        [(
            "Series Sync Started".to_owned(),
            "Processing 1 series in 1 chain(s) of 10 jobs each...".to_owned()
        )]
    );
    Ok(())
}

/// `fetchMetadata(refresh: $this->overwrite_existing)`: an overwrite takes the provider's plot
/// and the other series columns too, not just the metadata (#1938).
#[laravel::test]
async fn an_overwriting_series_run_refreshes_the_series_columns(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    fixture.series(playlist_id, "Show", true).await?;

    series_sync::process_playlist(&playlist(playlist_id).await?, None, true, None).await?;
    let pushed = queue.pushed::<FetchSeriesMetadata>();
    assert_eq!(pushed.len(), 1);
    assert!(pushed[0].job().options.overwrite_existing);
    assert!(pushed[0].job().options.refresh);
    Ok(())
}

#[laravel::test]
async fn a_finished_series_run_looks_up_tmdb_then_syncs_strm_files(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    tmdb_on_import(true).await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    fixture.series(playlist_id, "Show", true).await?;

    let context = json!({
        "sync_run_id": null,
        "total": 1,
        "notify": true,
        "overwrite_existing": false,
        "sync_stream_files": true,
        "started_at": 0.0,
    });
    series_sync::fetched(playlist_id, &context, Ok(&series_metadata::Outcome::default())).await?;
    let pushed = queue.pushed::<FetchTmdbIds>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(
        pushed[0].job().context["then"],
        json!([{
            "step": "series_strm",
            "ids": null,
            "playlist_id": playlist_id,
            "all_playlists": false,
            "user_id": fixture.user_id,
            "notify": true,
        }])
    );
    queue.assert_not_pushed::<SyncSeriesStrm>();
    assert_eq!(playlist(playlist_id).await?.status, "completed");
    let titles: Vec<String> = fixture.bell().await?.into_iter().map(|(title, _)| title).collect();
    assert_eq!(titles, ["Series Metadata Sync Complete"]);
    Ok(())
}

/// A run's failed fetches are reported, not counted as processed: every one failing is an
/// error, some of them a warning (#1939).
#[laravel::test]
async fn a_finished_series_run_reports_its_failed_fetches(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let context = json!({"sync_run_id": null, "total": 2, "notify": true, "sync_stream_files": false});

    let outcome = |failed| series_metadata::Outcome {
        processed: 2,
        failed,
        ..series_metadata::Outcome::default()
    };
    series_sync::fetched(playlist_id, &context, Ok(&outcome(2))).await?;
    series_sync::fetched(playlist_id, &context, Ok(&outcome(1))).await?;
    // Both land in the same second, so in either order
    let mut bodies: Vec<String> = fixture.bell().await?.into_iter().map(|(_, body)| body).collect();
    bodies.sort();
    assert_eq!(
        bodies,
        [
            "1 of 2 series metadata fetch(es) failed. Successful series were kept; failed ones will be retried on the next sync.",
            "All 2 series metadata fetch(es) failed. Previously fetched metadata was kept; nothing new was retrieved.",
        ]
    );
    Ok(())
}

#[laravel::test]
async fn a_finished_series_run_without_tmdb_syncs_strm_files(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    let context = json!({"sync_run_id": null, "total": 0, "notify": false, "sync_stream_files": true});
    series_sync::fetched(playlist_id, &context, Ok(&series_metadata::Outcome::default())).await?;
    queue.assert_not_pushed::<FetchTmdbIds>();
    let pushed = queue.pushed::<SyncSeriesStrm>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().options.series_ids, None);
    assert!(fixture.bell().await?.is_empty());
    Ok(())
}

#[laravel::test]
async fn a_failed_series_run_fails_the_playlist(_app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;

    series_sync::fetched(playlist_id, &json!({"sync_run_id": null}), Err("provider down")).await?;
    let playlist = playlist(playlist_id).await?;
    assert_eq!(playlist.status, "failed");
    assert_eq!(playlist.errors.as_deref(), Some("provider down"));
    Ok(())
}

#[laravel::test]
async fn fetched_series_items_sync_their_strm_files_and_toast(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let series_id = fixture.series(playlist_id, "Show", true).await?;

    let outcome = series_metadata::Outcome {
        fetched_ids: Some(vec![series_id]),
        succeeded_ids: Some(vec![series_id]),
        ..series_metadata::Outcome::default()
    };
    let context = json!({
        "sync_run_id": null,
        "items": true,
        "series_ids": [series_id],
        "notify": true,
        "overwrite_existing": false,
        "sync_stream_files": true,
    });
    series_sync::fetched(playlist_id, &context, Ok(&outcome)).await?;
    let pushed = queue.pushed::<SyncSeriesStrm>();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].job().options.series_ids, Some(vec![series_id]));
    assert_eq!(pushed[0].job().context["notify"], json!(false));
    assert_eq!(
        fixture.bell().await?,
        [(
            "Series Sync Completed".to_owned(),
            "Series sync completed successfully for \"Show\". Imported 0 episodes. .strm file sync is not enabled."
                .to_owned()
        )]
    );
    Ok(())
}

#[laravel::test]
async fn every_playlist_includes_disabled_series_linked_as_failovers(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let primary_playlist = fixture.playlist(Values::new()).await?;
    let failover_playlist = fixture.playlist(Values::new()).await?;
    let idle_playlist = fixture.playlist(Values::new()).await?;
    let primary = fixture.series(primary_playlist, "Show", true).await?;
    let failover = fixture.series(failover_playlist, "Show", false).await?;
    fixture.series(idle_playlist, "Other", false).await?;
    db::table("series_failovers")
        .insert(
            Values::new()
                .set("user_id", fixture.user_id)
                .set("series_id", primary)
                .set("series_failover_id", failover),
        )
        .await?;

    let request = Request {
        user_id: Some(fixture.user_id),
        ..Request::default()
    };
    series_sync::process_all(&request, None).await?;
    let playlists: Vec<i64> = queue
        .pushed::<FetchSeriesMetadata>()
        .iter()
        .map(|pushed| pushed.job().options.playlist_id)
        .collect();
    assert_eq!(playlists, [primary_playlist, failover_playlist]);
    Ok(())
}

#[laravel::test]
async fn synced_xtream_series_fetch_each_existing_enabled_series(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fixture = fixture().await?;
    let playlist_id = fixture.playlist(Values::new()).await?;
    let first = fixture.series(playlist_id, "First", true).await?;
    let second = fixture.series(playlist_id, "Second", true).await?;

    let outcome = SeriesOutcome {
        enabled_series_ids: vec![second, first + second + 1, first],
        ..SeriesOutcome::default()
    };
    series_synced(playlist_id, &outcome, None).await?;
    let named: Vec<Value> = queue
        .pushed::<FetchSeriesMetadata>()
        .iter()
        .map(|pushed| pushed.job().context["series_ids"].clone())
        .collect();
    assert_eq!(named, [json!([second]), json!([first])]);
    Ok(())
}
