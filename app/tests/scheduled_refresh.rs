//! The scheduler's refreshes (`app:refresh-playlist`, `app:refresh-epg` and the media server
//! integrations) and backups: stuck syncs reset, failed syncs retried after their cooldown,
//! and due ones queued.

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

async fn epg(user_id: i64, values: Values) -> laravel::Result<i64> {
    db::table("epgs")
        .insert_get_id(
            values
                .set("name", "Guide")
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user_id),
            "id",
        )
        .await
}

#[laravel::test]
async fn due_epgs_sync_with_schedules_directs_gates(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<app::jobs::ProcessEpgImport>();
    let alice = user().await?;
    let due = epg(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "completed")
            .set("sync_interval", "* * * * *")
            .set("synced", minutes_ago(10)),
    )
    .await?;
    // Schedules Direct waits an hour after a good sync, whatever the cron says
    let sd = |values: Values| {
        epg(
            alice,
            values
                .set("auto_sync", true)
                .set("source_type", "schedules_direct")
                .set("sync_interval", "* * * * *"),
        )
    };
    let sd_recent = sd(Values::new().set("status", "completed").set("synced", minutes_ago(10))).await?;
    let sd_due = sd(Values::new().set("status", "completed").set("synced", minutes_ago(61))).await?;
    // A failed one retries without the hour's wait, once past the cooldown
    let sd_failed = sd(Values::new()
        .set("status", "failed")
        .set("synced", minutes_ago(10))
        .set("updated_at", minutes_ago(24 * 60)))
    .await?;
    let sd_blocked = sd(Values::new()
        .set("status", "failed")
        .set("sd_auth_blocked_code", 4001)
        .set("updated_at", minutes_ago(24 * 60)))
    .await?;
    let sd_cooling = sd(Values::new()
        .set("status", "completed")
        .set("sd_login_cooldown_until", laravel::now().timestamp() + 30.minutes()))
    .await?;
    let failed_recently = epg(
        alice,
        Values::new()
            .set("auto_sync", true)
            .set("status", "failed")
            .set("sync_interval", "* * * * *")
            .set("updated_at", minutes_ago(5)),
    )
    .await?;

    assert_eq!(app::epg::scheduled_refresh::refresh_due_epgs().await?, 3);
    queue.assert_pushed_where::<app::jobs::ProcessEpgImport>(|job| job.epg_id == due && !job.force);
    queue.assert_pushed_where::<app::jobs::ProcessEpgImport>(|job| job.epg_id == sd_due && !job.force);
    queue.assert_pushed_where::<app::jobs::ProcessEpgImport>(|job| job.epg_id == sd_failed && job.force);
    for skipped in [sd_recent, sd_blocked, sd_cooling, failed_recently] {
        queue.assert_not_pushed_where::<app::jobs::ProcessEpgImport>(|job| job.epg_id == skipped);
    }
    Ok(())
}

#[laravel::test]
async fn an_epg_import_gone_quiet_is_reset(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let stuck = epg(
        alice,
        Values::new()
            .set("status", "processing")
            .set("processing", true)
            .set("synced", minutes_ago(300))
            .set("processing_started_at", minutes_ago(241))
            .set("updated_at", minutes_ago(1)),
    )
    .await?;
    // Legacy runs without a start count from their last update
    let legacy = epg(
        alice,
        Values::new()
            .set("status", "processing")
            .set("processing", true)
            .set("updated_at", minutes_ago(241)),
    )
    .await?;
    let busy = epg(
        alice,
        Values::new()
            .set("status", "processing")
            .set("processing", true)
            .set("processing_started_at", minutes_ago(30)),
    )
    .await?;

    app::epg::scheduled_refresh::refresh_due_epgs().await?;
    let status = |id: i64| db::table("epgs").filter(col("id").eq(id)).value::<String>("status");
    assert_eq!(status(stuck).await?.as_deref(), Some("pending"));
    assert_eq!(status(legacy).await?.as_deref(), Some("pending"));
    assert_eq!(status(busy).await?.as_deref(), Some("processing"));
    let (processing, started, synced): (bool, Option<Timestamp>, Option<Timestamp>) = db::table("epgs")
        .select(["processing", "processing_started_at", "synced"])
        .filter(col("id").eq(stuck))
        .first()
        .await?
        .or_abort(404)?;
    assert_eq!((processing, started, synced), (false, None, None));
    Ok(())
}

async fn integration(user_id: i64, values: Values) -> laravel::Result<i64> {
    db::table("media_server_integrations")
        .insert_get_id(
            values
                .set("name", "Jellyfin")
                .set("type", "jellyfin")
                .set("user_id", user_id)
                .set("playlist_id", playlist(user_id, Values::new()).await?),
            "id",
        )
        .await
}

#[laravel::test]
async fn due_media_servers_sync_on_their_schedule(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<app::jobs::StartMediaServerSync>();
    let alice = user().await?;
    let on = || Values::new().set("enabled", true).set("auto_sync", true);
    let never_synced = integration(alice, on()).await?;
    let due = integration(
        alice,
        on().set("sync_interval", "0 * * * *")
            .set("last_synced_at", minutes_ago(61)),
    )
    .await?;
    let recent = integration(
        alice,
        on().set("sync_interval", "0 0 1 1 *")
            .set("last_synced_at", minutes_ago(5)),
    )
    .await?;
    let off = integration(alice, on().set("auto_sync", false)).await?;
    let disabled = integration(alice, on().set("enabled", false)).await?;

    assert_eq!(app::media::scheduled_refresh::refresh_due_integrations().await?, 2);
    for queued in [never_synced, due] {
        queue.assert_pushed_where::<app::jobs::StartMediaServerSync>(|job| job.integration_id == queued);
    }
    for skipped in [recent, off, disabled] {
        queue.assert_not_pushed_where::<app::jobs::StartMediaServerSync>(|job| job.integration_id == skipped);
    }
    Ok(())
}

async fn general_setting(name: &str, payload: serde_json::Value) -> laravel::Result<()> {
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
                    .set("payload", payload),
            ],
            ["group", "name"],
            ["payload", "locked"],
        )
        .await?;
    Ok(())
}

#[laravel::test]
async fn scheduled_backups_run_when_on_and_due(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<app::jobs::CreateBackup>();
    general_setting("auto_backup_database_schedule", serde_json::json!("* * * * *")).await?;
    general_setting("auto_backup_database", serde_json::json!(false)).await?;
    assert!(!app::backup::queue_scheduled().await?);

    general_setting("auto_backup_database", serde_json::json!(true)).await?;
    general_setting("auto_backup_database_max_backups", serde_json::json!(3)).await?;
    assert!(app::backup::queue_scheduled().await?);
    queue.assert_pushed_where::<app::jobs::CreateBackup>(|job| {
        !job.include_files
            && job
                .prune
                .as_ref()
                .is_some_and(|prune| prune.max_backups == 3 && prune.delete_after_days == 0)
    });
    Ok(())
}

#[laravel::test]
async fn the_epg_cache_health_check_fixes_the_cached_flags(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<app::jobs::StartEpgCache>();
    let alice = user().await?;
    let cached = |status: &str| Values::new().set("is_cached", true).set("status", status.to_string());
    let missing = epg(alice, cached("completed")).await?;
    let processing = epg(alice, cached("processing")).await?;
    let built = epg(alice, Values::new().set("is_cached", false).set("status", "completed")).await?;
    let uuid = |id: i64| async move {
        db::table("epgs")
            .filter(col("id").eq(id))
            .value::<laravel::str::Uuid>("uuid")
            .await
            .map(|uuid| uuid.expect("an EPG").to_string())
    };
    let built_uuid = uuid(built).await?;
    let directory = app::support::storage::local_disk().join("epg-cache").join(&built_uuid);
    std::fs::create_dir_all(directory.join("v2"))?;
    std::fs::write(
        directory.join("v2/metadata.json"),
        serde_json::json!({"cache_created": laravel::now().timestamp().as_second()}).to_string(),
    )?;

    let rebuilt = app::epg::scheduled_refresh::check_cache_health().await;
    std::fs::remove_dir_all(&directory)?;
    assert_eq!(rebuilt?, 1);

    let is_cached = |id: i64| db::table("epgs").filter(col("id").eq(id)).value::<bool>("is_cached");
    assert_eq!(is_cached(missing).await?, Some(false));
    assert_eq!(is_cached(processing).await?, Some(true));
    assert_eq!(is_cached(built).await?, Some(true));
    let missing_uuid = uuid(missing).await?;
    queue.assert_pushed_times::<app::jobs::StartEpgCache>(1);
    queue.assert_pushed_where::<app::jobs::StartEpgCache>(|job| job.uuid == missing_uuid && !job.notify);
    Ok(())
}

#[laravel::test]
async fn every_xtream_profile_is_refreshed_in_one_job(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<app::jobs::RefreshPlaylistProfiles>();
    let alice = user().await?;
    assert!(!app::playlist::profiles::queue_refresh_all().await?);

    let xtream = playlist(alice, Values::new().set("profiles_enabled", true).set("xtream", true)).await?;
    let m3u = playlist(alice, Values::new().set("profiles_enabled", true).set("xtream", false)).await?;
    let mut profile_ids = Vec::new();
    for playlist_id in [xtream, m3u] {
        profile_ids.push(
            db::table("playlist_profiles")
                .insert_get_id(
                    Values::new()
                        .set("playlist_id", playlist_id)
                        .set("user_id", alice)
                        .set("name", "Account")
                        .set("username", "user")
                        .set("password", "pass"),
                    "id",
                )
                .await?,
        );
    }

    assert!(app::playlist::profiles::queue_refresh_all().await?);
    let xtream_profile: i64 = profile_ids[0];
    queue.assert_pushed_where::<app::jobs::RefreshPlaylistProfiles>(|job| {
        job.pause && job.profiles.len() == 1 && job.profiles[0].profile_id == xtream_profile
    });
    Ok(())
}

#[laravel::test]
async fn the_proxy_webhook_is_registered_once_unless_forced(_app: Application) -> laravel::Result<()> {
    let url = "http://resolver.test/api/m3u-proxy/webhooks";
    let http = laravel::http::client::fake().with("*/webhooks*", serde_json::json!({"webhooks": []}));
    assert!(app::proxy::client::register_webhook(url, false).await?);
    http.assert_sent(|request| {
        let body = request.data();
        request.method() == "POST"
            && body["url"] == url
            && body["events"].as_array().is_some_and(|events| events.len() == 4)
    });
    drop(http);

    let http = laravel::http::client::fake().with("*/webhooks*", serde_json::json!({"webhooks": [{"url": url}]}));
    assert!(!app::proxy::client::register_webhook(url, false).await?);
    http.assert_not_sent(|request| request.method() == "POST");
    drop(http);

    // `--force` removes the listed webhook and registers it again
    let http = laravel::http::client::fake().with("*/webhooks*", serde_json::json!({"webhooks": [{"url": url}]}));
    assert!(app::proxy::client::register_webhook(url, true).await?);
    http.assert_sent(|request| {
        request.method() == "DELETE"
            && request
                .url()
                .ends_with(&format!("?webhook_url={}", app::support::url::urlencode(url)))
    });
    http.assert_sent(|request| request.method() == "POST" && request.data()["url"] == url);
    Ok(())
}
