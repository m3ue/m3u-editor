//! The editor's schedule (`routes/console.php`), as its tasks move from PHP's `schedule:run`.
//! The container runs it with `schedule:work`. Overlap locks are kept in Redis, which every
//! process shares.

use laravel::schedule::{self, Schedule};
use laravel::time::ToSpan;

use crate::jobs::EnforceDvrRetention;
use crate::support::settings::GeneralSettings;

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.use_cache("redis");

    // `app:refresh-playlist`: sync the playlists that are due
    schedule
        .call(refresh_playlists)
        .name("app:refresh-playlist")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:refresh-epg`: sync the EPGs that are due
    schedule
        .call(refresh_epgs)
        .name("app:refresh-epg")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:refresh-media-server-integrations`: sync the media server integrations that are due
    schedule
        .call(refresh_media_servers)
        .name("app:refresh-media-server-integrations")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:run-scheduled-backups`: back the database up on the Backups schedule
    schedule
        .call(run_scheduled_backups)
        .name("app:run-scheduled-backups")
        .every_minute()
        .without_overlapping_for(15.minutes());

    // `app:refresh-sports-aed-epg`: refresh the sports AED profiles' games, which clears
    // their cached EPG files when those change
    schedule
        .call(refresh_sports_aed)
        .name("app:refresh-sports-aed-epg")
        .every_fifteen_minutes()
        .without_overlapping_for(15.minutes());

    // `app:epg-cache-health-check`: rebuild invalid EPG caches and mark valid ones cached
    schedule
        .call(check_epg_cache_health)
        .name("app:epg-cache-health-check")
        .every_fifteen_minutes()
        .without_overlapping_for(15.minutes());

    // `app:refresh-playlist-profiles`: refresh the provider info of every Xtream profile
    schedule
        .call(refresh_playlist_profiles)
        .name("app:refresh-playlist-profiles")
        .every_fifteen_minutes()
        .without_overlapping_for(15.minutes());

    // `m3u-proxy:register-webhook`: keep the editor's webhook registered with m3u-proxy
    // (proxy restarts, delayed startup)
    schedule
        .call(register_proxy_webhook)
        .name("m3u-proxy:register-webhook")
        .every_five_minutes()
        .without_overlapping_for(15.minutes())
        .when(proxy_integration_enabled);

    // `plugins:check-updates`: the plugins' GitHub releases, every PLUGIN_UPDATE_CHECK_FREQUENCY
    // hours on the hour
    schedule
        .command("plugins:check-updates")
        .hourly()
        .without_overlapping_for(30.minutes())
        .when(plugin_update_check_due);

    // `plugins:recover-stale-runs`: plugin runs whose worker stopped are marked stale
    schedule
        .command("plugins:recover-stale-runs")
        .every_minute()
        .without_overlapping_for(5.minutes())
        .when(plugins_enabled);

    // `plugins:run-scheduled`: the plugins' own schedules (each checks its cron every minute)
    schedule
        .command("plugins:run-scheduled")
        .every_minute()
        .without_overlapping_for(5.minutes())
        .when(plugins_enabled);

    // `app:close-abandoned-stream-history`: end the watch history sessions the proxy never
    // reported closed, a day old or with a stream the proxy no longer has
    schedule
        .call(close_abandoned_stream_history)
        .name("app:close-abandoned-stream-history")
        .hourly()
        .without_overlapping_for(15.minutes())
        .when(proxy_integration_enabled);

    // `networks:regenerate-schedules`: regenerate the network schedules that are running out
    schedule
        .call(regenerate_network_schedules)
        .name("networks:regenerate-schedules")
        .hourly()
        .without_overlapping_for(15.minutes())
        .when(proxy_integration_enabled);

    // `app:resolve-pending-aiostreams-candidates`: resolve a capped batch of the AIOStreams
    // movies and episodes that never resolved a stream (never the resolved ones: link rot is
    // handled at playback instead)
    schedule
        .call(resolve_pending_aiostreams)
        .name("app:resolve-pending-aiostreams-candidates")
        .hourly()
        .without_overlapping_for(15.minutes())
        .when(aiostreams_enabled);

    // `app:update-check`: the latest published version, and the recent releases saved for
    // the release logs page
    schedule
        .call(check_for_updates)
        .name("app:update-check")
        .hourly()
        .without_overlapping_for(15.minutes());

    // `app:refresh-dynamic-groups`: refresh the TMDB Dynamic Groups (trending, popular and
    // so on) apart from playlist syncs
    schedule
        .call(refresh_dynamic_groups)
        .name("app:refresh-dynamic-groups")
        .every_minute()
        .when(|| in_app_timezone("15 4 * * *"))
        .without_overlapping_for(15.minutes());

    // `app:logo-cleanup --force`: delete expired cached logos
    schedule
        .call(clean_up_logos)
        .name("app:logo-cleanup")
        .every_minute()
        .when(|| in_app_timezone("0 0 * * *"))
        .without_overlapping_for(15.minutes());

    // `app:prune-old-notifications --days=7`
    schedule
        .call(prune_old_notifications)
        .name("app:prune-old-notifications")
        .every_minute()
        .when(|| in_app_timezone("0 0 * * *"))
        .without_overlapping_for(15.minutes());

    // `app:check-subscription-expirations`: tell owners of Xtream subscriptions nearing expiry
    schedule
        .call(check_subscription_expirations)
        .name("app:check-subscription-expirations")
        .every_minute()
        .when(|| in_app_timezone("0 9 * * *"))
        .without_overlapping_for(15.minutes());

    // `model:prune`: delete each prunable model's expired rows
    schedule
        .call(prune_models)
        .name("model:prune")
        .every_minute()
        .when(|| in_app_timezone("0 0 * * *"))
        .without_overlapping_for(15.minutes());

    // `cache:cleanup`: remove cached files whose channel or episode left its playlist
    // (playlists with automatic retention), and the group, prefetch and Radarr retention
    schedule
        .call(clean_up_cached_content)
        .name("cache:cleanup")
        .every_minute()
        .when(cached_content_enabled)
        .when(|| in_app_timezone("0 3 * * *"))
        .without_overlapping_for(15.minutes());

    // `cache:cleanup-orphans`: delete the cache rows that never got a file
    schedule
        .call(clean_up_cached_content_orphans)
        .name("cache:cleanup-orphans")
        .every_minute()
        .when(cached_content_enabled)
        .when(|| in_app_timezone("30 3 * * *"))
        .without_overlapping_for(15.minutes());

    // `SweepArrCacheFailback`: hand the arr-sourced cache requests an Arr can't deliver
    // (a failed download, or nothing within 24 hours) to the provider
    schedule
        .call(sweep_arr_cache_failback)
        .name("arr-cache-failback")
        .every_ten_minutes()
        .when(cached_content_enabled)
        .without_overlapping_for(15.minutes());

    // `queue:prune-failed --hours=48`, for the worker's own failed jobs (`rust_failed_jobs`)
    schedule
        .command("queue:flush --hours=48")
        .every_minute()
        .when(|| in_app_timezone("0 0 * * *"))
        .without_overlapping_for(15.minutes());

    // `app:dvr-scheduler-tick`: start due recordings, stop ended ones, resume lost ones
    schedule
        .call(dvr_tick)
        .name("app:dvr-scheduler-tick")
        .every_minute()
        .without_overlapping_for(15.minutes())
        .when(dvr_enabled);

    // `dvr-retention-cleanup`: queued only while DVR is in use, so an hourly no-op job
    // doesn't start the DVR queue supervisor on installs that never use DVR
    schedule
        .call(queue_dvr_retention)
        .name("dvr-retention-cleanup")
        .hourly()
        .without_overlapping_for(15.minutes())
        .when(dvr_enabled)
        .when(dvr_in_use);
}

async fn refresh_playlists() -> laravel::Result<()> {
    let queued = crate::playlist::scheduled_refresh::refresh_due_playlists().await?;
    tracing::debug!(queued, "dispatched playlists for refresh");
    Ok(())
}

async fn refresh_epgs() -> laravel::Result<()> {
    let queued = crate::epg::scheduled_refresh::refresh_due_epgs().await?;
    tracing::debug!(queued, "dispatched EPGs for refresh");
    Ok(())
}

async fn refresh_media_servers() -> laravel::Result<()> {
    let queued = crate::media::scheduled_refresh::refresh_due_integrations().await?;
    tracing::debug!(queued, "dispatched media server integrations for refresh");
    Ok(())
}

async fn run_scheduled_backups() -> laravel::Result<()> {
    if crate::backup::queue_scheduled().await? {
        tracing::info!("queued the scheduled backup");
    }
    Ok(())
}

async fn refresh_sports_aed() -> laravel::Result<()> {
    let profiles = crate::sports::refresh::queue_aed_refreshes().await?;
    tracing::debug!(profiles, "refreshed games for sports AED profiles");
    Ok(())
}

async fn check_epg_cache_health() -> laravel::Result<()> {
    let rebuilt = crate::epg::scheduled_refresh::check_cache_health().await?;
    tracing::debug!(rebuilt, "checked the EPG caches");
    Ok(())
}

async fn refresh_playlist_profiles() -> laravel::Result<()> {
    crate::playlist::profiles::queue_refresh_all().await?;
    Ok(())
}

/// Whether `expression` names this minute in the editor's timezone. PHP's schedule reads its
/// times in `config('app.timezone')` (which the settings set), where this one reads UTC, so
/// the daily tasks run every minute behind this check.
async fn in_app_timezone(expression: &'static str) -> bool {
    match GeneralSettings::load().await {
        Ok(settings) => crate::support::cron::is_due(expression, &settings.timezone(), laravel::now().timestamp()),
        Err(error) => {
            tracing::warn!("schedule: the settings couldn't be read: {error}");
            false
        }
    }
}

async fn refresh_dynamic_groups() -> laravel::Result<()> {
    let queued = crate::media::dynamic_groups::queue_daily_refreshes().await?;
    tracing::info!("Queued a Dynamic Groups refresh for {queued} playlist(s).");
    Ok(())
}

async fn clean_up_logos() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let cleared = laravel::task::spawn_blocking(move || crate::media::logo_cache::clear_expired(&settings)).await?;
    tracing::info!("Cleared {cleared} logo cache files.");
    Ok(())
}

async fn prune_old_notifications() -> laravel::Result<()> {
    crate::notifications::prune_older_than(7).await?;
    Ok(())
}

async fn prune_models() -> laravel::Result<()> {
    for (table, pruned) in crate::support::prune::prune_models().await? {
        if pruned > 0 {
            tracing::info!("{pruned} {table} records have been pruned.");
        }
    }
    Ok(())
}

async fn check_subscription_expirations() -> laravel::Result<()> {
    crate::playlist::subscription_expiry::check_all().await
}

/// `config('proxy.proxy_integration_enabled')`.
async fn proxy_integration_enabled() -> bool {
    crate::xtream::features::proxy_integration_enabled()
}

async fn close_abandoned_stream_history() -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    let closed =
        crate::proxy::history::close_abandoned(&timezone).await? + crate::proxy::history::close_gone(&timezone).await?;
    if closed > 0 {
        tracing::info!("Closed {closed} abandoned watch history sessions.");
    }
    Ok(())
}

async fn regenerate_network_schedules() -> laravel::Result<()> {
    let queued = crate::network::scheduled::regenerate_due_schedules().await?;
    tracing::debug!(queued, "queued network schedule regenerations");
    Ok(())
}

/// `config('services.aiostreams.enabled')`.
async fn aiostreams_enabled() -> bool {
    crate::xtream::features::aiostreams_config_enabled()
}

async fn resolve_pending_aiostreams() -> laravel::Result<()> {
    let (channels, episodes) =
        crate::media::aiostreams_pending::resolve_pending(crate::media::aiostreams_pending::LIMIT).await?;
    tracing::debug!(channels, episodes, "resolving pending AIOStreams entries");
    Ok(())
}

/// Nothing to do without a failover resolver URL to call back on.
async fn register_proxy_webhook() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    if let Some(url) = crate::proxy::streams::webhook_url(&settings) {
        crate::proxy::client::register_webhook(&url, false).await?;
    }
    Ok(())
}

/// `config('proxy.proxy_integration_enabled') && config('dvr.dvr_enabled')`, which gate the
/// DVR tasks.
async fn check_for_updates() -> laravel::Result<()> {
    let check = crate::support::update_check::run().await;
    if check.update_available() {
        tracing::info!(
            "Update available! Latest version: {}, installed version: {}",
            check.remote,
            check.installed
        );
    }
    tracing::debug!(releases = check.releases, "fetched the recent releases");
    Ok(())
}

async fn cached_content_enabled() -> bool {
    crate::config::cached_content_enabled()
}

async fn clean_up_cached_content() -> laravel::Result<()> {
    let cleanup = crate::media::cached_content_retention::cleanup().await?;
    tracing::info!(?cleanup, "cleaned up cached content");
    Ok(())
}

async fn clean_up_cached_content_orphans() -> laravel::Result<()> {
    let deleted = crate::media::cached_content_retention::cleanup_orphans(7).await?;
    tracing::info!("Deleted {deleted} orphaned cache row(s).");
    Ok(())
}

async fn sweep_arr_cache_failback() -> laravel::Result<()> {
    crate::media::arr_failback::sweep().await
}

async fn plugins_enabled() -> bool {
    crate::config::editor().plugins_enabled()
}

/// `cron("0 */{$hours} * * *")`, while plugins and their update check are on.
async fn plugin_update_check_due() -> bool {
    let config = crate::config::editor();
    if !config.plugins_enabled() || !config.plugin_update_check_enabled() {
        return false;
    }
    let hour: i64 = laravel::now().strftime("%H").to_string().parse().unwrap_or(0);
    hour % config.plugin_update_check_frequency() == 0
}

async fn dvr_enabled() -> bool {
    crate::xtream::features::proxy_integration_enabled() && crate::xtream::features::dvr_enabled()
}

/// A failed check queues the run anyway, as in PHP.
async fn dvr_in_use() -> bool {
    crate::dvr::retention::dvr_in_use().await.unwrap_or(true)
}

async fn dvr_tick() -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    crate::dvr::tick::tick(laravel::now().timestamp(), &timezone).await;
    Ok(())
}

async fn queue_dvr_retention() -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    EnforceDvrRetention {
        options: crate::dvr::retention::Options {
            default_disk: crate::dvr::files::default_disk(),
            disks: crate::dvr::retention::local_disks().await?,
            now: None,
        },
        timezone: Some(settings.timezone_name()),
        context: serde_json::json!([]),
    }
    .dispatch()
    .await?;
    Ok(())
}
