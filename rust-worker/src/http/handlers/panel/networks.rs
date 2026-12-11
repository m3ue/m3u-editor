//! The networks resource's actions (`App\Panel\Networks\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::jobs::GenerateNetworkSchedule;
use crate::models::Network;

/// `GenerateNetworkSchedules`: the networks, and whether the schedule starts over
/// (`['sometimes', 'boolean']`).
#[laravel::input]
#[validate(anyone)]
struct Schedule {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    reset: bool,
}

/// `POST /internal/panel/networks/schedule` (`GenerateNetworkSchedules`): each regeneration
/// queued, restarting a running broadcast once a fresh schedule is ready.
pub(super) async fn schedule(call: &Call<'_>) -> laravel::Result<Response> {
    let Schedule { ids, reset } = call.input().await?;
    let networks = call
        .owned_records(
            Network::query(),
            Network::id,
            Network::user_id,
            &ids,
            "Network not found.",
        )
        .await?;
    for network in &networks {
        GenerateNetworkSchedule::requested(network, reset).dispatch().await?;
    }
    Ok(php_json(200, &json!({ "generating": ids })))
}
