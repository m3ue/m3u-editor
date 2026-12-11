//! The scheduler's `app:refresh-playlist`: stuck syncs reset, failed syncs retried after their
//! cooldown, and due playlists queued.

use app::jobs::ProcessPlaylistImport;
use app::playlist::scheduled_refresh::refresh_due_playlists;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Alice")
                .set("email", "alice@example.com")
                .set("password", "unused"),
            "id",
        )
        .await
}

fn minutes_ago(minutes: i64) -> Timestamp {
    laravel::now().timestamp() - minutes.minutes()
}

async fn playlist(user_id: i64, values: Values) -> laravel::Result<i64> {
    db::table("playlists")
        .insert_get_id(
            values
                .set("name", "News")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await
}

/// A playlist whose last sync failed 20 minutes ago, with three automatic retries.
async fn failed(user_id: i64) -> laravel::Result<i64> {
    playlist(
        user_id,
        Values::new()
            .set("auto_sync", true)
            .set("status", "failed")
            // Not due again for most of a year
            .set("sync_interval", "0 0 1 1 *")
            .set("synced", minutes_ago(20))
            .set("auto_resync_on_failure", true)
            .set("auto_resync_retries", 3)
            .set("resync_attempt", 0)
            .set("updated_at", minutes_ago(20)),
    )
    .await
}

async fn column<T: db::FromRow>(id: i64, name: &str) -> laravel::Result<T> {
    db::table("playlists")
        .select([name])
        .filter(col("id").eq(id))
        .first::<T>()
        .await?
        .or_abort(404)
}

#[laravel::test]
async fn a_failed_sync_retries_after_its_cooldown_until_its_attempts_run_out(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user().await?;
    let news = failed(alice).await?;

    // Within the 15 minute cooldown
    db::table("playlists")
        .filter(col("id").eq(news))
        .update(Values::new().set("updated_at", minutes_ago(5)))
        .await?;
    assert_eq!(refresh_due_playlists().await?, 0);
    queue.assert_nothing_pushed();

    db::table("playlists")
        .filter(col("id").eq(news))
        .update(Values::new().set("updated_at", minutes_ago(20)))
        .await?;
    assert_eq!(refresh_due_playlists().await?, 1);
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| {
        job.playlist_id == news && job.force && job.sync_run_id.is_some()
    });
    assert_eq!(column::<i16>(news, "resync_attempt").await?, 1);
    Ok(())
}

#[laravel::test]
async fn a_failed_sync_out_of_retries_waits_for_its_schedule(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user().await?;
    let news = failed(alice).await?;
    db::table("playlists")
        .filter(col("id").eq(news))
        .update(
            Values::new()
                .set("resync_attempt", 3)
                .set("updated_at", minutes_ago(20)),
        )
        .await?;
    assert_eq!(refresh_due_playlists().await?, 0);
    queue.assert_nothing_pushed();

    // Due again: a fresh set of attempts, and a forced import as it failed
    db::table("playlists")
        .filter(col("id").eq(news))
        .update(
            Values::new()
                .set("sync_interval", "* * * * *")
                .set("updated_at", minutes_ago(20)),
        )
        .await?;
    assert_eq!(refresh_due_playlists().await?, 1);
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == news && job.force);
    assert_eq!(column::<i16>(news, "resync_attempt").await?, 0);
    Ok(())
}

#[laravel::test]
async fn due_playlists_sync_on_their_schedule(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user().await?;
    let due = playlist(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "completed")
            .set("sync_interval", "* * * * *")
            .set("synced", minutes_ago(20)),
    )
    .await?;
    // Never synced, so due
    let fresh = playlist(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "pending")
            .set("sync_interval", "0 0 1 1 *"),
    )
    .await?;
    let later = playlist(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "completed")
            .set("sync_interval", "0 0 1 1 *")
            .set("synced", minutes_ago(20)),
    )
    .await?;
    let manual = playlist(
        alice,
        Values::new()
            .set("status", "completed")
            .set("sync_interval", "* * * * *")
            .set("auto_sync", false),
    )
    .await?;
    let network = playlist(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "completed")
            .set("is_network_playlist", true),
    )
    .await?;

    assert_eq!(refresh_due_playlists().await?, 2);
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == due && !job.force);
    queue.assert_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == fresh);
    for skipped in [later, manual, network] {
        queue.assert_not_pushed_where::<ProcessPlaylistImport>(|job| job.playlist_id == skipped);
    }
    Ok(())
}

#[laravel::test]
async fn a_sync_gone_quiet_is_reset_and_its_runs_failed(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ProcessPlaylistImport>();
    let alice = user().await?;
    let stuck = playlist(
        alice,
        Values::new()
            .set("status", "processing")
            .set("auto_sync", false)
            .set("synced", minutes_ago(300))
            .set("processing", serde_json::json!({"live_processing": true, "other": 1}))
            .set("updated_at", minutes_ago(241)),
    )
    .await?;
    let busy = playlist(
        alice,
        Values::new()
            .set("status", "processing")
            .set("auto_sync", false)
            .set("updated_at", minutes_ago(30)),
    )
    .await?;
    for playlist_id in [stuck, busy] {
        db::table("sync_runs")
            .insert(
                Values::new()
                    .set("playlist_id", playlist_id)
                    .set("user_id", alice)
                    .set("status", "running")
                    .set("trigger", "test")
                    .set("phases", serde_json::json!([]))
                    .set("phase_statuses", serde_json::json!({}))
                    .set("context", serde_json::json!({}))
                    .set("started_at", minutes_ago(241)),
            )
            .await?;
    }

    refresh_due_playlists().await?;
    assert_eq!(column::<String>(stuck, "status").await?, "pending");
    assert_eq!(column::<Option<Timestamp>>(stuck, "synced").await?, None);
    assert_eq!(
        column::<serde_json::Value>(stuck, "processing").await?,
        serde_json::json!({"live_processing": false, "vod_processing": false, "series_processing": false, "other": 1})
    );
    assert_eq!(column::<String>(busy, "status").await?, "processing");
    let status = |playlist_id: i64| {
        db::table("sync_runs")
            .filter(col("playlist_id").eq(playlist_id))
            .value::<String>("status")
    };
    assert_eq!(status(stuck).await?.as_deref(), Some("failed"));
    assert_eq!(status(busy).await?.as_deref(), Some("running"));
    queue.assert_nothing_pushed();
    Ok(())
}
