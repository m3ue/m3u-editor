use laravel::console::{Console, command};
use serde_json::json;

use crate::jobs::GenerateNetworkSchedule;
use crate::models::{BroadcastNetwork, NetworkProgramme};
use crate::network::broadcast::{Broadcaster, Tick};
use crate::network::schedule::Options;
use crate::support::app_time;

/// Manage continuous broadcasting for networks: boot recovery, then a tick over every
/// broadcasting network (or the one given) on an interval. Exceptions back off rather than end
/// the loop.
#[command("network:broadcast")]
pub async fn broadcast(
    /// Specific network UUID to broadcast (omit for all).
    network: Option<String>,
    /// Run once and exit instead of looping.
    #[arg(long)]
    once: bool,
    /// Seconds between worker ticks.
    #[arg(long, default_value_t = 5)]
    interval: u64,
    console: &mut Console,
) -> laravel::Result<()> {
    let service = Broadcaster::load().await?;
    let single = match network {
        Some(uuid) => {
            let Some(network) = find_by_uuid(&uuid).await? else {
                console.error(format!("Network not found: {uuid}"));
                return Err(laravel::Error::msg(format!("Network not found: {uuid}")));
            };
            console.info(format!("Starting broadcast worker for: {}", network.name));
            Some(network)
        }
        None => {
            console.info("Starting broadcast worker for all enabled networks");
            None
        }
    };

    if once {
        let networks = match single {
            Some(network) => vec![network],
            None => {
                let networks = Broadcaster::broadcasting_networks().await?;
                console.info(format!("Found {} enabled network(s)", networks.len()));
                networks
            }
        };
        for mut network in networks {
            let result = service.tick(&mut network).await?;
            display(console, &network.name, &result);
        }
        return Ok(());
    }

    // After a container restart, broadcasts that should be running are cleaned up and marked
    // to start again
    let recovered = service.perform_boot_recovery(single.clone()).await?;
    if recovered > 0 {
        match &single {
            Some(network) => console.info(format!("Boot recovery: marked {} for broadcast restart", network.name)),
            None => console.info(format!(
                "Boot recovery: marked {recovered} network(s) for broadcast restart"
            )),
        }
    }
    console.info("Running in continuous mode (Ctrl+C to stop)...");
    console.info(format!("Tick interval: {interval} seconds"));

    let mut backoff = 1;
    loop {
        let pass = async {
            let networks = match &single {
                Some(network) => vec![network.clone()],
                None => Broadcaster::broadcasting_networks().await?,
            };
            let mut results = Vec::new();
            for mut network in networks {
                let result = service.tick(&mut network).await?;
                results.push((network.name, result));
            }
            Ok::<_, laravel::Error>(results)
        };
        match pass.await {
            Ok(results) => {
                for (name, result) in results {
                    if result.action != "monitoring" {
                        display(console, &name, &result);
                    }
                }
                backoff = 1;
                laravel::task::sleep(std::time::Duration::from_secs(interval)).await;
            }
            Err(error) => {
                match &single {
                    Some(network) => tracing::error!(
                        network = network.id,
                        error = %error,
                        "Network broadcast worker exception (single network)"
                    ),
                    None => tracing::error!(error = %error, "Network broadcast worker exception (all networks)"),
                }
                laravel::task::sleep(std::time::Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
            }
        }
    }
}

/// `displayTickResult()`.
fn display(console: &mut Console, name: &str, result: &Tick) {
    let message = match result.action {
        "started" => format!(
            "Started broadcasting: {}",
            result.programme.as_deref().unwrap_or("Unknown")
        ),
        "waiting_for_connection" => "Started (waiting for connection)".into(),
        "stopped" => "Stopped broadcasting".into(),
        "stopped_no_content" => "Stopped (no content scheduled)".into(),
        "monitoring" => format!("Running ({}s remaining)", result.remaining_seconds.unwrap_or(0)),
        "none" => "No action needed".into(),
        action => format!("Action: {action}"),
    };
    let icon = if result.success { "✓" } else { "✗" };
    console.line(format!("{icon} [{name}] {message}"));
    if matches!(result.action, "started" | "stopped" | "stopped_no_content") {
        tracing::info!(
            network = name,
            action = result.action,
            success = result.success,
            "Network broadcast: {}",
            result.action
        );
    }
}

/// Enable a network for broadcasting, generate its schedule and start the broadcast.
#[command("network:broadcast:ensure")]
pub async fn ensure(
    /// Network UUID or id.
    network: String,
    console: &mut Console,
) -> laravel::Result<()> {
    // Numeric ids and UUIDs are looked up apart, so Postgres never casts one to the other
    let found = if !network.is_empty() && network.bytes().all(|byte| byte.is_ascii_digit()) {
        Broadcaster::find(crate::support::numbers::int(&network)).await?
    } else {
        find_by_uuid(&network).await?
    };
    let Some(mut found) = found else {
        console.error(format!("Network not found: {network}"));
        return Err(laravel::Error::msg(format!("Network not found: {network}")));
    };
    console.info(format!("Ensuring network broadcasting for: {}", found.name));

    let service = Broadcaster::load().await?;
    if !found.broadcast_enabled {
        laravel::db::table("networks")
            .filter(laravel::db::col("id").eq(found.id))
            .update(laravel::db::Values::new().set("broadcast_enabled", true))
            .await?;
        found.broadcast_enabled = true;
        console.info("Enabled broadcasting on network");
    }

    // A missing schedule is generated first, and the generation restarts the broadcast.
    // Manual schedules are built in the Schedule Builder, so the restart reports why it can't.
    let programmes = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.eq(found.id))
        .count()
        .await?;
    if programmes == 0 {
        let schedule_type = crate::models::Network::query()
            .filter(crate::models::Network::id.eq(found.id))
            .value(crate::models::Network::schedule_type)
            .await?
            .unwrap_or_default();
        if schedule_type != "manual" {
            GenerateNetworkSchedule {
                options: Options {
                    network_id: found.id,
                    force_reset: false,
                    now: None,
                },
                timezone: app_time::timezone(None).iana_name().map(str::to_owned),
                context: json!({
                    "network_id": found.id,
                    "force_reset": false,
                    "notify": false,
                    "restart_broadcast": true,
                }),
            }
            .dispatch()
            .await?;
            console.info("Schedule generation queued; the broadcast starts once it is generated");
            return Ok(());
        }
        console.warn("Manual schedule has no programmes to broadcast");
    }

    console.info("Starting/restarting broadcast via heal");
    match service.restart(&mut found).await {
        Ok(true) => console.info("Broadcast started (or already running)"),
        // On-demand mode deferring the start until a viewer connects is healthy
        Ok(false) if service.is_waiting_for_connection(&found) => {
            console.info("Broadcast deferred - waiting for viewer connection (on-demand)")
        }
        Ok(false) => {
            let reason = found.broadcast_error.clone().unwrap_or_else(|| "unknown reason".into());
            console.error(format!("Broadcast did not start: {reason}"));
            return Err(laravel::Error::msg(format!("Broadcast did not start: {reason}")));
        }
        Err(error) => {
            tracing::error!(network_id = found.id, error = %error, "Failed to start broadcast via ensure command");
            console.error(format!("Failed to start broadcast: {error}"));
            return Err(error);
        }
    }
    Ok(())
}

/// Heal stale broadcast state for networks whose FFmpeg processes are gone: the process cleared
/// (keeping the programme and offset so it resumes) and the broadcast started again.
#[command("network:broadcast:heal")]
pub async fn heal(
    /// Do not modify state, only report.
    #[arg(long)]
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let service = Broadcaster::load().await?;
    let networks = BroadcastNetwork::query()
        .filter(BroadcastNetwork::broadcast_pid.is_not_null())
        .get()
        .await?;
    console.info(format!("Checking {} networks with broadcast pids", networks.len()));

    for mut network in networks {
        if service.is_process_running(&network).await {
            continue;
        }
        let old_pid = network.broadcast_pid.unwrap_or_default();
        console.line(format!(
            "Stale broadcast found for network {} ({}) pid={old_pid}",
            network.id,
            network.uuid_string()
        ));
        if dry_run {
            continue;
        }
        service.heal(&mut network).await?;
        tracing::warn!(
            network_id = network.id,
            uuid = network.uuid_string(),
            old_pid,
            "HLS_METRIC: broadcast_healed"
        );
        console.info(format!("Healed network {}", network.id));
        if service.start_requested(&mut network).await? {
            console.info(format!("Restarted broadcast for network {}", network.id));
        } else {
            console.warn(format!("Failed to restart broadcast for network {}", network.id));
        }
    }
    Ok(())
}

/// `Network::where('uuid', $uuid)->first()`: an invalid UUID matches nothing.
async fn find_by_uuid(uuid: &str) -> laravel::Result<Option<BroadcastNetwork>> {
    let Ok(uuid) = uuid.parse::<laravel::str::Uuid>() else {
        return Ok(None);
    };
    BroadcastNetwork::query()
        .filter(BroadcastNetwork::uuid.eq(uuid))
        .first()
        .await
}
