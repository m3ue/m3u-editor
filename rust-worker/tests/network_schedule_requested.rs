//! The schedule the panel's Generate Schedule queues (`GenerateNetworkSchedules::queueRegeneration()`):
//! the owner is notified, and only a fresh schedule restarts a running broadcast.

use app::jobs::GenerateNetworkSchedule;
use app::models::Network;
use laravel::db::{self, Values};
use laravel::testing::prelude::*;

async fn network(broadcasting: bool) -> laravel::Result<Network> {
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
        .set("user_id", user_id);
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
