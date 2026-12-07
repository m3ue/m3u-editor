//! The networks resource's actions (`App\Panel\Networks\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call, request_job};
use crate::http::response::php_json;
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

/// `POST /internal/panel/networks/schedule` (`GenerateNetworkSchedules`): the editor queues
/// each regeneration, restarting a running broadcast once a fresh schedule is ready.
pub(super) async fn schedule(call: &Call<'_>) -> laravel::Result<Response> {
    let Schedule { ids, reset } = call.input().await?;
    call.owned(
        Network::query(),
        Network::id,
        Network::user_id,
        &ids,
        "Network not found.",
    )
    .await?;
    for id in &ids {
        request_job(
            "regenerate_network_schedule",
            json!({ "network_id": id, "reset": reset }),
        )
        .await?;
    }
    Ok(php_json(200, &json!({ "generating": ids })))
}
