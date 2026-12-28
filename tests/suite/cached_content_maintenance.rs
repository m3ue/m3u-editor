//! The cached content schedule: the Arr failback sweep (the editor's `SweepArrCacheFailback`),
//! `cache:cleanup`'s sweep of files whose channel left an automatic-retention playlist, and
//! `cache:cleanup-orphans`.

use std::sync::atomic::{AtomicI64, Ordering};

use app::jobs::DownloadCachedContentFile;
use app::media::{arr_failback, cached_content_retention};
use app::support::app_time;
use laravel::crypt;
use laravel::db::{self, Values, col};
use laravel::http::client::{self, Request};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Value, json};

static NEXT_ID: AtomicI64 = AtomicI64::new(1_000_000);

struct Owner {
    user_id: i64,
    playlist_id: i64,
}

async fn owner() -> laravel::Result<Owner> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret")
                // A `.test` server may resolve to a private address, which only an admin's may use
                .set("is_admin", true),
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
    Ok(Owner { user_id, playlist_id })
}

/// A Radarr or Sonarr with caching and failback on.
async fn arr(owner: &Owner, kind: &str, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
    db::table("arr_integrations")
        .insert_get_id(
            overrides(
                Values::new()
                    .set("name", kind)
                    .set("type", kind)
                    .set("url", format!("http://{kind}.test"))
                    .set("api_key", crypt::encrypt_string("arr-key")?)
                    .set("user_id", owner.user_id)
                    .set("enabled", true)
                    .set("cache_enabled", true)
                    .set("cache_failback", true),
            ),
            "id",
        )
        .await
}

fn hours_ago(hours: i64) -> laravel::time::civil::DateTime {
    app_time::column(app_time::instant() - hours.hours(), &app_time::timezone(None))
}

/// A cache row (a Pending arr-tracked movie, TMDB 550, requested five minutes ago, unless
/// `overrides` says otherwise).
async fn row(owner: &Owner, arr_id: Option<i64>, overrides: impl FnOnce(Values) -> Values) -> laravel::Result<i64> {
    db::table("cached_content_files")
        .insert_get_id(
            overrides(
                Values::new()
                    .set("uuid", laravel::str::uuid())
                    .set("user_id", owner.user_id)
                    .set("playlist_id", owner.playlist_id)
                    .set("cacheable_type", "App\\Models\\Channel")
                    .set("cacheable_id", NEXT_ID.fetch_add(1, Ordering::Relaxed))
                    .set("content_type", "movie")
                    .set("tmdb_id", "550")
                    .set("content_fingerprint", laravel::str::uuid().to_string())
                    .set("status", "pending")
                    .set("source", "arr")
                    .set("arr_integration_id", arr_id)
                    .set(
                        "arr_requested_at",
                        app_time::column(app_time::instant() - 5.minutes(), &app_time::timezone(None)),
                    ),
            ),
            "id",
        )
        .await
}

fn episode(values: Values) -> Values {
    values
        .set("cacheable_type", "App\\Models\\Episode")
        .set("content_type", "episode")
        .set("tmdb_id", None::<String>)
        .set("tvdb_id", "81189")
        .set("season_number", 2)
        .set("episode_number", 3)
}

/// `(source, status)` of a row, `None` once it's gone.
async fn state(id: i64) -> laravel::Result<Option<(String, String)>> {
    db::table("cached_content_files")
        .select(["source", "status"])
        .filter(col("id").eq(id))
        .first()
        .await
}

fn queued(state: &str, tmdb_id: i64, status: &str) -> Value {
    json!({"records": [{"status": status, "trackedDownloadState": state, "movie": {"tmdbId": tmdb_id, "title": "Fight Club"}}]})
}

/// Radarr: its status, `queue`, the library lookup (TMDB 550 as movie 1550, with
/// `has_file`), and the unmonitor GET and PUT.
fn radarr(queue: Value, has_file: bool, healthy: bool) -> client::HttpFake {
    client::fake().with("radarr.test/*", move |request: &Request| {
        let url = request.url();
        if url.contains("/system/status") {
            return if healthy {
                client::response().json(json!({"version": "5.0"}))
            } else {
                client::response().status(500)
            };
        }
        if url.contains("/queue") {
            return client::response().json(queue.clone());
        }
        if url.contains("/movie?tmdbId=550") {
            return client::response().json(json!([{"id": 1550, "tmdbId": 550, "hasFile": has_file}]));
        }
        if url.ends_with("/movie/1550") {
            return client::response().json(json!({"id": 1550, "monitored": true}));
        }
        client::response().status(404)
    })
}

fn unmonitored_movie(http: &client::HttpFake) -> bool {
    http.recorded().iter().any(|(request, _)| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "PUT" && request.url().ends_with("/movie/1550") && body["monitored"] == json!(false)
    })
}

#[laravel::test]
async fn falls_back_on_a_failed_download_and_unmonitors_the_movie(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = radarr(queued("failedPending", 550, "warning"), false, true);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let id = row(&owner, Some(radarr), |values| values).await?;

    arr_failback::sweep().await?;

    assert_eq!(state(id).await?, Some(("provider".into(), "pending".into())));
    queue.assert_pushed_where::<DownloadCachedContentFile>(|job| job.cached_content_file_id == id);
    assert!(unmonitored_movie(&http));
    Ok(())
}

#[laravel::test]
async fn waits_on_an_active_download_however_long_it_takes(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = radarr(queued("downloading", 550, "downloading"), false, true);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let id = row(&owner, Some(radarr), |values| {
        values.set("arr_requested_at", hours_ago(48))
    })
    .await?;

    arr_failback::sweep().await?;

    assert_eq!(state(id).await?, Some(("arr".into(), "pending".into())));
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn falls_back_on_a_stuck_import_only_after_the_deadline(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = radarr(queued("importBlocked", 550, "completed"), false, true);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let fresh = row(&owner, Some(radarr), |values| values).await?;
    let stale = row(&owner, Some(radarr), |values| {
        values.set("arr_requested_at", hours_ago(25))
    })
    .await?;

    arr_failback::sweep().await?;

    assert_eq!(state(fresh).await?, Some(("arr".into(), "pending".into())));
    assert_eq!(state(stale).await?, Some(("provider".into(), "pending".into())));
    queue.assert_pushed_times::<DownloadCachedContentFile>(1);
    Ok(())
}

#[laravel::test]
async fn drops_the_row_once_the_arr_has_the_file(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = radarr(json!({"records": []}), true, true);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let id = row(&owner, Some(radarr), |values| {
        values.set("arr_requested_at", hours_ago(48))
    })
    .await?;

    arr_failback::sweep().await?;

    assert_eq!(state(id).await?, None);
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn falls_back_once_the_deadline_passes_without_a_download(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let _http = radarr(json!({"records": []}), false, true);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let waiting = row(&owner, Some(radarr), |values| values).await?;
    let late = row(&owner, Some(radarr), |values| {
        values.set("arr_requested_at", hours_ago(25))
    })
    .await?;

    arr_failback::sweep().await?;

    assert_eq!(state(waiting).await?, Some(("arr".into(), "pending".into())));
    assert_eq!(state(late).await?, Some(("provider".into(), "pending".into())));
    queue.assert_pushed_where::<DownloadCachedContentFile>(|job| job.cached_content_file_id == late);
    Ok(())
}

#[laravel::test]
async fn skips_the_sweep_when_the_arr_is_unreachable(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = radarr(json!({"records": []}), false, false);
    let owner = owner().await?;
    let radarr = arr(&owner, "radarr", |values| values).await?;
    let id = row(&owner, Some(radarr), |values| {
        values.set("arr_requested_at", hours_ago(48))
    })
    .await?;

    arr_failback::sweep().await?;

    assert_eq!(state(id).await?, Some(("arr".into(), "pending".into())));
    queue.assert_nothing_pushed();
    http.assert_not_sent(|request| request.url().contains("/queue"));
    Ok(())
}

#[laravel::test]
async fn falls_back_a_failed_episode_and_unmonitors_just_that_episode(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = client::fake().with("sonarr.test/*", |request: &Request| {
        let url = request.url();
        if url.contains("/system/status") {
            return client::response().json(json!({"version": "4.0"}));
        }
        if url.contains("/queue") {
            return client::response().json(json!({"records": [{
                "status": "failed",
                "trackedDownloadState": "failed",
                "series": {"tvdbId": 81189, "title": "Breaking Bad"},
                "episode": {"seasonNumber": 2, "episodeNumber": 3},
            }]}));
        }
        if url.contains("/episode/monitor") {
            return client::response().json(json!([]));
        }
        if url.contains("/episode") {
            return client::response().json(json!([
                {"id": 202, "seasonNumber": 2, "episodeNumber": 2, "hasFile": false},
                {"id": 203, "seasonNumber": 2, "episodeNumber": 3, "hasFile": false},
            ]));
        }
        if url.contains("/series/lookup") {
            return client::response().json(json!([{"id": 9, "tvdbId": 81189}]));
        }
        client::response().status(404)
    });
    let owner = owner().await?;
    let sonarr = arr(&owner, "sonarr", |values| values).await?;
    let id = row(&owner, Some(sonarr), episode).await?;
    let other = row(&owner, Some(sonarr), |values| episode(values).set("episode_number", 2)).await?;

    arr_failback::sweep().await?;

    assert_eq!(state(id).await?, Some(("provider".into(), "pending".into())));
    assert_eq!(state(other).await?, Some(("arr".into(), "pending".into())));
    queue.assert_pushed_times::<DownloadCachedContentFile>(1);
    http.assert_sent(|request| {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or_default();
        request.method() == "PUT" && body == json!({"episodeIds": [203], "monitored": false})
    });
    Ok(())
}

#[laravel::test]
async fn stops_tracking_rows_whose_integration_no_longer_fails_back(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<DownloadCachedContentFile>();
    let http = radarr(json!({"records": []}), false, true);
    let owner = owner().await?;
    let off = arr(&owner, "radarr", |values| values.set("cache_failback", false)).await?;
    let released = row(&owner, Some(off), |values| {
        values.set("arr_requested_at", hours_ago(48))
    })
    .await?;
    let orphaned = row(&owner, None, |values| values).await?;
    let provider = row(&owner, Some(off), |values| values.set("source", "provider")).await?;

    arr_failback::sweep().await?;

    assert_eq!(state(released).await?, None);
    assert_eq!(state(orphaned).await?, None);
    assert!(state(provider).await?.is_some());
    queue.assert_nothing_pushed();
    http.assert_nothing_sent();
    Ok(())
}

#[laravel::test]
async fn cleanup_orphans_deletes_old_rows_that_never_got_a_file(_app: Application) -> laravel::Result<()> {
    let owner = owner().await?;
    let old = |values: Values| values.set("source", "provider").set("updated_at", hours_ago(8 * 24));
    let orphan = row(&owner, None, old).await?;
    let recent = row(&owner, None, |values| {
        values.set("source", "provider").set("updated_at", hours_ago(24))
    })
    .await?;
    let downloading = row(&owner, None, |values| old(values).set("status", "downloading")).await?;
    let tracked = row(&owner, None, |values| old(values).set("source", "arr")).await?;
    let cached = row(&owner, None, |values| old(values).set("file_path", "movies/550.mkv")).await?;

    assert_eq!(cached_content_retention::cleanup_orphans(7).await?, 1);

    assert_eq!(state(orphan).await?, None);
    for id in [recent, downloading, tracked, cached] {
        assert!(state(id).await?.is_some(), "row {id} was deleted");
    }
    Ok(())
}

#[laravel::test]
async fn cleanup_deletes_finished_files_whose_channel_left_an_automatic_playlist(
    _app: Application,
) -> laravel::Result<()> {
    let automatic = owner().await?;
    let manual = owner().await?;
    db::table("playlists")
        .filter(col("id").eq(manual.playlist_id))
        .update(Values::new().set("cache_retention_mode", "manual"))
        .await?;
    let channel: i64 = db::table("channels")
        .insert_get_id(
            Values::new()
                .set("user_id", automatic.user_id)
                .set("playlist_id", automatic.playlist_id)
                .set("title", "Movie")
                .set("is_vod", true)
                .set("enabled", true),
            "id",
        )
        .await?;
    let completed = |values: Values| values.set("source", "provider").set("status", "completed");
    let gone = row(&automatic, None, |values| {
        completed(values).set("cacheable_id", channel + 1000)
    })
    .await?;
    let present = row(&automatic, None, |values| {
        completed(values).set("cacheable_id", channel)
    })
    .await?;
    let pending = row(&automatic, None, |values| {
        values.set("source", "provider").set("cacheable_id", channel + 1001)
    })
    .await?;
    let kept = row(&manual, None, |values| {
        completed(values).set("cacheable_id", channel + 1002)
    })
    .await?;

    let cleanup = cached_content_retention::cleanup().await?;

    assert_eq!(cleanup.deleted, 1);
    assert_eq!(state(gone).await?, None);
    for id in [present, pending, kept] {
        assert!(state(id).await?.is_some(), "row {id} was deleted");
    }
    Ok(())
}
