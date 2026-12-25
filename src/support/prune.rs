//! `model:prune` (daily): each `Prunable`/`MassPrunable` model's `prunable()` rows deleted. None
//! of them has a `pruning()` hook or delete listener, so each is one delete. Timestamps are the
//! editor's wall clock.

use laravel::db::{self, col};
use laravel::time::ToSpan;

use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// Returns each table and how many rows it pruned, in the order PHP finds the models.
pub async fn prune_models() -> laravel::Result<Vec<(&'static str, u64)>> {
    let settings = GeneralSettings::load().await?;
    let now = app_time::column(app_time::instant(), &settings.timezone());
    let days_ago = |days: i64| now.checked_sub(days.days()).unwrap_or(now);
    let hours_ago = |hours: i64| now.checked_sub(hours.hours()).unwrap_or(now);
    let editor = crate::config::editor();
    let mut pruned = Vec::new();

    // `ArrQueueEvent`: completed snapshots (display aids) after 48 hours, real events after 30 days
    let arr = delete(
        "arr_queue_events",
        (col("event_type").eq("CompletedSnapshot") & col("last_event_at").lt(hours_ago(48)))
            | (col("event_type").ne("CompletedSnapshot") & col("last_event_at").lt(days_ago(30))),
    );
    pruned.push(("arr_queue_events", arr.await?));

    // `DeviceAuthorization`
    pruned.push((
        "device_authorizations",
        delete(
            "device_authorizations",
            col("expires_at").lt(now) | col("consumed_at").lt(hours_ago(1)),
        )
        .await?,
    ));

    // `DynamicGroupItemSnapshot`
    pruned.push((
        "dynamic_group_item_snapshots",
        delete("dynamic_group_item_snapshots", col("captured_at").lt(days_ago(30))).await?,
    ));

    // `EpgMapCandidate`: applied or skipped after 30 days, any after 90
    pruned.push((
        "epg_map_candidates",
        delete(
            "epg_map_candidates",
            (col("status").is_in(["applied", "skipped"]) & col("updated_at").lt(days_ago(30)))
                | col("updated_at").lt(days_ago(90)),
        )
        .await?,
    ));

    // `PlaylistSyncStatus`
    pruned.push((
        "playlist_sync_statuses",
        delete("playlist_sync_statuses", col("created_at").lt(days_ago(30))).await?,
    ));

    // `PluginRun`: finished runs after `PLUGIN_RUN_RETENTION_DAYS`
    pruned.push((
        "extension_plugin_runs",
        delete(
            "extension_plugin_runs",
            col("status").is_not_in(["running"]) & col("created_at").lt(days_ago(editor.plugin_run_retention_days())),
        )
        .await?,
    ));

    // A plugin's entries past their `ttl`
    pruned.push((
        "extension_plugin_entries",
        delete(
            "extension_plugin_entries",
            col("expires_at").le(laravel::time::Timestamp::now().as_second()),
        )
        .await?,
    ));

    // `PluginInstallReview`: installed and discarded ones after 90 days
    pruned.push((
        "plugin_install_reviews",
        delete(
            "plugin_install_reviews",
            col("status").is_in(["installed", "discarded"]) & col("updated_at").lt(days_ago(90)),
        )
        .await?,
    ));

    // `ProviderMigrationPlanRow`: abandoned previews after six hours
    pruned.push((
        "provider_migration_plan_rows",
        delete("provider_migration_plan_rows", col("created_at").lt(hours_ago(6))).await?,
    ));

    // `PushDeviceToken`
    let stale_days = editor.push_relay_stale_days();
    pruned.push((
        "push_device_tokens",
        delete("push_device_tokens", col("last_seen_at").lt(days_ago(stale_days))).await?,
    ));

    // `QueueMonitor` (`config('queue-monitor.retention_days', 7)`, a file the editor doesn't have)
    pruned.push((
        "queue_monitor",
        delete("queue_monitor", col("created_at").le(days_ago(7))).await?,
    ));

    // `StreamWatchSession`: after Proxy > Watch History's retention, never at 0
    let retention = settings
        .value("proxy_watch_history_retention_days")
        .map_or(30, crate::support::json::int);
    let sessions = if retention > 0 {
        delete("stream_watch_sessions", col("started_at").lt(days_ago(retention))).await?
    } else {
        0
    };
    pruned.push(("stream_watch_sessions", sessions));

    // `SyncRun`: finished runs after 30 days
    pruned.push((
        "sync_runs",
        delete(
            "sync_runs",
            col("status").is_not_in(["running"]) & col("created_at").lt(days_ago(30)),
        )
        .await?,
    ));

    // `TvDevice`: unrevoked devices unseen for `PUSH_RELAY_STALE_DAYS`
    pruned.push((
        "tv_devices",
        delete(
            "tv_devices",
            col("revoked_at").is_null() & col("last_seen_at").lt(days_ago(stale_days)),
        )
        .await?,
    ));

    // `TvDeviceLog::RETENTION_DAYS`
    pruned.push((
        "tv_device_logs",
        delete("tv_device_logs", col("created_at").lt(days_ago(30))).await?,
    ));

    // `TvNotification`: read ones after a week, any after 30 days
    pruned.push((
        "tv_notifications",
        delete(
            "tv_notifications",
            (col("read_at").is_not_null() & col("read_at").lt(days_ago(7))) | col("created_at").lt(days_ago(30)),
        )
        .await?,
    ));

    Ok(pruned)
}

async fn delete(table: &str, filter: db::Condition) -> laravel::Result<u64> {
    db::table(table).filter(filter).delete().await
}
