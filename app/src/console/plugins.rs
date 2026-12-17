//! The plugin commands: `plugins:sync-official`, which the container runs at boot,
//! `plugins:check-updates`, which the schedule runs every `PLUGIN_UPDATE_CHECK_FREQUENCY` hours,
//! `plugins:run-scheduled`, which it runs every minute, and `plugins:recover-stale-runs`, which
//! it runs every minute too.

use laravel::console::{Console, command};

use crate::plugins::{manager, official};

/// `plugins:sync-official`: retires the plugins built for another plugin API (an upgrade's PHP
/// plugins: an official one back to installable, any other off the list), then lists the
/// official plugins the editor doesn't have yet, so an admin can install them.
#[command("plugins:sync-official")]
pub async fn sync_official(console: &mut Console) -> laravel::Result<()> {
    let retired = manager::retire_incompatible().await?;
    if retired > 0 {
        console.info(format!("Retired {retired} plugin(s) built for another plugin API."));
    }
    let seeded = official::seed().await?;
    console.info(format!("Seeded {seeded} official plugin(s)."));
    Ok(())
}

/// `plugins:check-updates`: each plugin's newest GitHub release built for this host's plugin API.
#[command("plugins:check-updates")]
pub async fn check_updates(console: &mut Console) -> laravel::Result<()> {
    let (updates, failed) = official::check_updates().await?;
    console.info(format!("{updates} plugin update(s) available."));
    for repository in failed {
        console.warn(format!("Couldn't check {repository} for updates."));
    }
    Ok(())
}

/// `plugins:run-scheduled`: queues the plugins' schedules that are due this minute.
#[command("plugins:run-scheduled")]
pub async fn run_scheduled(console: &mut Console) -> laravel::Result<()> {
    let queued = manager::run_due_schedules().await?;
    if queued > 0 {
        console.info(format!("Queued {queued} scheduled plugin run(s)."));
    }
    Ok(())
}

/// `plugins:recover-stale-runs`: marks the plugin runs whose worker stopped as stale (see
/// `manager::recover_stale_runs`).
#[command("plugins:recover-stale-runs")]
pub async fn recover_stale_runs(
    /// Minutes without a heartbeat before a run is marked stale (`PLUGIN_STALE_HEARTBEAT_MINUTES`).
    #[arg(long)]
    minutes: Option<i64>,
    /// Minutes a run with no heartbeat, or a queued run, waits before it's marked stale
    /// (`PLUGIN_STALE_MINIMUM_RUNTIME_MINUTES`).
    #[arg(long)]
    minimum_runtime: Option<i64>,
    console: &mut Console,
) -> laravel::Result<()> {
    if minutes.is_some_and(|minutes| minutes < 1) {
        return Err(laravel::Error::msg(
            "Heartbeat expiry minutes must be a whole number of at least 1.",
        ));
    }
    if minimum_runtime.is_some_and(|minutes| minutes < 1) {
        return Err(laravel::Error::msg(
            "Minimum runtime minutes must be a whole number of at least 1.",
        ));
    }
    let config = crate::config::editor();
    let recovered = manager::recover_stale_runs(
        minutes.unwrap_or_else(|| config.plugin_stale_heartbeat_minutes()),
        minimum_runtime.unwrap_or_else(|| config.plugin_stale_minimum_runtime_minutes()),
    )
    .await?;
    console.info(format!("Recovered {recovered} stale plugin run(s)."));
    Ok(())
}
