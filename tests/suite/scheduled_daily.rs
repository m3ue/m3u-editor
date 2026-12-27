//! The scheduler's daily tasks: Dynamic Groups refreshed, expired logos cleared, old
//! notifications pruned, and owners told of expiring Xtream subscriptions once per state.

use app::jobs::RefreshDynamicGroups;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Json, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::json;

async fn user() -> laravel::Result<i64> {
    db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "Alice")
                .set("email", format!("{}@example.test", laravel::str::uuid()))
                .set("password", "unused"),
            "id",
        )
        .await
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

async fn setting(name: &str, value: serde_json::Value) -> laravel::Result<()> {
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

async fn notifications(user_id: i64) -> laravel::Result<Vec<serde_json::Value>> {
    db::table("notifications")
        .filter(col("notifiable_id").eq(user_id))
        .pluck("data")
        .await
}

#[laravel::test]
async fn dynamic_groups_refresh_for_playlists_with_an_enabled_rule(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<RefreshDynamicGroups>();
    let alice = user().await?;
    let config = |enabled: bool| Values::new().set("dynamic_groups_config", Json(json!([{"enabled": enabled}])));
    let on = playlist(alice, config(true)).await?;
    let off = playlist(alice, config(false)).await?;
    playlist(alice, Values::new()).await?;

    assert_eq!(app::media::dynamic_groups::queue_daily_refreshes().await?, 1);
    queue.assert_pushed_where::<RefreshDynamicGroups>(|job| job.playlist_id == on);
    queue.assert_not_pushed_where::<RefreshDynamicGroups>(|job| job.playlist_id == off);
    Ok(())
}

#[laravel::test]
async fn notifications_older_than_a_week_are_pruned(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    for days in [8, 1] {
        let created = laravel::now().timestamp() - laravel::time::ToSpan::hours(days * 24);
        db::table("notifications")
            .insert(
                Values::new()
                    .set("id", laravel::str::uuid())
                    .set("type", "Filament\\Notifications\\DatabaseNotification")
                    .set("notifiable_type", "App\\Models\\User")
                    .set("notifiable_id", alice)
                    .set("data", Json(json!({"title": format!("{days} days")})))
                    .set("created_at", created),
            )
            .await?;
    }
    assert_eq!(app::notifications::prune_older_than(7).await?, 1);
    assert_eq!(notifications(alice).await?, [json!({"title": "1 days"})]);
    Ok(())
}

#[laravel::test]
async fn expired_logos_and_their_orphaned_metadata_are_cleared(_app: Application) -> laravel::Result<()> {
    let disk = app::support::storage::local_disk();
    let directory = disk.join(app::media::logo_cache::CACHE_DIRECTORY);
    std::fs::create_dir_all(&directory).unwrap();
    let name = |suffix: &str| format!("logo_test_{}{suffix}", std::process::id());
    let write = |file: &str, hours_old: u64| {
        let path = directory.join(file);
        std::fs::write(&path, b"x").unwrap();
        let written = std::time::SystemTime::now() - std::time::Duration::from_secs(hours_old * 3_600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(written)
            .unwrap();
        path
    };
    // One original gone with its metadata; another kept by its fresh size copy. Logos expire
    // at 30 days, not once day 31 is reached (#1993)
    let old = write(&name("a.png"), 30 * 24 + 1);
    let old_meta = write(&name("a.meta.json"), 30 * 24 + 1);
    let stale = write(&name("b.png"), 40 * 24);
    let fresh_copy = write(&name("b@w200.webp"), 30 * 24 - 1);
    let kept_meta = write(&name("b.meta.json"), 40 * 24);

    let cleared = app::media::logo_cache::clear_expired(&GeneralSettings::default());
    let exists = [&old, &old_meta, &stale, &fresh_copy, &kept_meta].map(|path| path.exists());
    for path in [&fresh_copy, &kept_meta] {
        let _ = std::fs::remove_file(path);
    }
    assert!(cleared >= 3);
    assert_eq!(exists, [false, false, false, true, true]);
    Ok(())
}

#[laravel::test]
async fn expiring_subscriptions_are_announced_once_per_state(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let in_three_days = laravel::now().timestamp().as_second() + 3 * 86_400 - 60;
    let status = |expires: i64| json!({"user_info": {"exp_date": expires.to_string()}}).to_string();
    playlist(
        alice,
        Values::new()
            .set("xtream", true)
            .set("xtream_status", status(in_three_days)),
    )
    .await?;
    let far = playlist(
        alice,
        Values::new()
            .set("xtream", true)
            .set("xtream_status", status(in_three_days + 30 * 86_400)),
    )
    .await?;

    // Off by default
    app::playlist::subscription_expiry::check_all().await?;
    assert!(notifications(alice).await?.is_empty());

    setting("alerts_on_subscription_expiring", json!(true)).await?;
    app::playlist::subscription_expiry::check_all().await?;
    app::playlist::subscription_expiry::check_all().await?;
    let sent = notifications(alice).await?;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["title"], "Subscription expiring soon");
    assert!(
        sent[0]["body"]
            .as_str()
            .is_some_and(|body| body.starts_with("News expires in 3 days, on "))
    );

    // Expired now: told once more
    db::table("playlists")
        .filter(col("id").eq(far))
        .update(Values::new().set("xtream_status", status(laravel::now().timestamp().as_second() - 60)))
        .await?;
    app::playlist::subscription_expiry::check_all().await?;
    let sent = notifications(alice).await?;
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().any(|data| data["title"] == "Subscription expired"));
    Ok(())
}

#[laravel::test]
async fn model_prune_deletes_each_models_expired_rows(_app: Application) -> laravel::Result<()> {
    let alice = user().await?;
    let playlist_id = playlist(alice, Values::new()).await?;
    let days_ago = |days: i64| laravel::now().timestamp() - laravel::time::ToSpan::hours(days * 24);
    let run = |status: &'static str, days: i64| {
        db::table("sync_runs").insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("status", status)
                .set("phases", Json(json!([])))
                .set("phase_statuses", Json(json!({})))
                .set("context", Json(json!({})))
                .set("created_at", days_ago(days)),
            "id",
        )
    };
    let old: i64 = run("completed", 31).await?;
    let running: i64 = run("running", 31).await?;
    let recent: i64 = run("completed", 2).await?;
    for (code, expires_in_days) in [("OLD", -1), ("NEW", 1)] {
        db::table("device_authorizations")
            .insert(
                Values::new()
                    .set("device_code", code)
                    .set("user_code", code)
                    .set("expires_at", days_ago(-expires_in_days)),
            )
            .await?;
    }

    let pruned = app::support::prune::prune_models().await?;
    let count = |table: &str| pruned.iter().find(|(name, _)| *name == table).map(|(_, count)| *count);
    assert_eq!(count("sync_runs"), Some(1));
    assert_eq!(count("device_authorizations"), Some(1));
    let runs: Vec<i64> = db::table("sync_runs").order_by(col("id").asc()).pluck("id").await?;
    assert_eq!(runs, [running, recent]);
    assert!(!runs.contains(&old));
    let codes: Vec<String> = db::table("device_authorizations").pluck("device_code").await?;
    assert_eq!(codes, ["NEW"]);
    Ok(())
}
