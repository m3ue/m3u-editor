//! The plugin commands: `plugins:sync-official`, which the container runs at boot,
//! `plugins:check-updates`, which the schedule runs every `PLUGIN_UPDATE_CHECK_FREQUENCY` hours,
//! and `plugins:run-scheduled`, which it runs every minute.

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
