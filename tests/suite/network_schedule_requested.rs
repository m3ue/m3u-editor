//! The schedule the panel's Generate Schedule queues (`GenerateNetworkSchedules::queueRegeneration()`):
//! the owner is notified, and only a fresh schedule restarts a running broadcast.

use app::jobs::{ControlNetworkBroadcast, GenerateNetworkSchedule};
use app::models::Network;
use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::testing::prelude::*;
use serde_json::Value;

async fn network(broadcasting: bool) -> laravel::Result<Network> {
    network_with(broadcasting, "sequential", None).await
}

/// A network, with an id of its own when given: the job locks `network-schedule:{id}` in the
/// shared Redis, and every test database numbers its networks from 1.
async fn network_with(broadcasting: bool, schedule_type: &str, id: Option<i64>) -> laravel::Result<Network> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let mut values = Values::new()
        .set("name", "Network")
        .set("uuid", laravel::str::uuid())
        .set("user_id", user_id)
        .set("schedule_type", schedule_type);
    if let Some(id) = id {
        values = values.set("id", id);
    }
    if broadcasting {
        values = values
            .set(
                "broadcast_started_at",
                laravel::time::civil::date(2026, 12, 9).at(10, 0, 0, 0),
            )
            .set("broadcast_pid", 42);
    }
    let id: i64 = db::table("networks").insert_get_id(values, "id").await?;
    Ok(Network::query()
        .filter(Network::id.eq(id))
        .first()
        .await?
        .expect("the network"))
}

#[laravel::test]
async fn restarts_a_running_broadcast_only_for_a_fresh_schedule(_app: Application) -> laravel::Result<()> {
    let network = network(true).await?;

    let continued = GenerateNetworkSchedule::requested(&network, false);
    assert_eq!(continued.options.network_id, network.id);
    assert!(!continued.options.force_reset);
    assert_eq!(continued.options.now, None);
    assert_eq!(
        continued.context,
        json!({ "network_id": network.id, "force_reset": false, "notify": true, "restart_broadcast": false })
    );

    let fresh = GenerateNetworkSchedule::requested(&network, true);
    assert!(fresh.options.force_reset);
    assert_eq!(
        fresh.context,
        json!({ "network_id": network.id, "force_reset": true, "notify": true, "restart_broadcast": true })
    );
    Ok(())
}

#[laravel::test]
async fn leaves_a_stopped_broadcast_alone(_app: Application) -> laravel::Result<()> {
    let network = network(false).await?;

    assert!(!network.is_broadcasting());
    let fresh = GenerateNetworkSchedule::requested(&network, true);
    assert_eq!(fresh.context["restart_broadcast"], json!(false));
    Ok(())
}

/// The titles and bodies of a user's database notifications.
async fn notifications(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    let rows: Vec<String> = db::table("notifications")
        .filter(col("notifiable_id").eq(user_id))
        .pluck("data")
        .await?;
    Ok(rows
        .iter()
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .map(|data| {
            (
                data["title"].as_str().unwrap_or_default().to_owned(),
                data["body"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect())
}

#[laravel::test]
async fn notifies_the_owner_and_restarts_the_broadcast_once_generated(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ControlNetworkBroadcast>();
    // A manual schedule generates nothing, deterministically
    let network = network_with(true, "manual", Some(7101)).await?;

    GenerateNetworkSchedule::requested(&network, true)
        .dispatch_sync()
        .await?;

    assert_eq!(
        notifications(network.user_id).await?,
        vec![(
            "Schedule Generated".to_owned(),
            "Fresh schedule generated for Network.".to_owned()
        )]
    );
    queue.assert_pushed_where::<ControlNetworkBroadcast>(|job| job.network_id == network.id && job.action == "restart");
    Ok(())
}

#[laravel::test]
async fn a_quiet_regeneration_notifies_nobody(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake().only::<ControlNetworkBroadcast>();
    let network = network_with(true, "manual", Some(7102)).await?;

    GenerateNetworkSchedule::requested_quietly(network.id)
        .dispatch_sync()
        .await?;

    assert!(notifications(network.user_id).await?.is_empty());
    queue.assert_nothing_pushed();
    Ok(())
}
