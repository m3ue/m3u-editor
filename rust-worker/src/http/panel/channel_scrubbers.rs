//! The channel scrubbers resource's actions (`App\Panel\ChannelScrubbers\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call, Changes, request_job};
use crate::http::response::php_json;
use crate::models::ChannelScrubber;

/// `RunChannelScrubbers`: the scrubbers, and whether this is a restart (`['sometimes', 'boolean']`).
#[laravel::input]
#[validate(anyone)]
struct Run {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    restart: bool,
}

/// `CancelChannelScrubbers`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// The scrubbers `ids` names, in its order, once the user owns each (or is an admin).
async fn scrubbers(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<ChannelScrubber>> {
    call.owned_records(
        ChannelScrubber::query(),
        ChannelScrubber::id,
        ChannelScrubber::user_id,
        ids,
        "ChannelScrubber not found.",
    )
    .await
}

fn by_id(id: i64) -> laravel::db::Builder<ChannelScrubber> {
    ChannelScrubber::query().filter(ChannelScrubber::id.eq(id))
}

/// `POST /internal/panel/channel-scrubbers/run` (`RunChannelScrubbers`): a run skips the
/// scrubbers already pending or processing; a restart doesn't.
pub(super) async fn run(call: &Call<'_>) -> laravel::Result<Response> {
    let Run { ids, restart } = call.input().await?;
    let mut started = Vec::with_capacity(ids.len());
    for scrubber in scrubbers(call, &ids).await? {
        if !restart && matches!(scrubber.status.as_str(), "processing" | "pending") {
            continue;
        }
        Changes::default()
            .status(&scrubber.status, "processing")
            .zero("progress", scrubber.progress)
            .save(call, by_id(scrubber.id))
            .await?;
        request_job(
            "process_channel_scrubber",
            json!({ "channel_scrubber_id": scrubber.id }),
        )
        .await?;
        started.push(scrubber.id);
    }
    Ok(php_json(200, &json!({ "started": started })))
}

/// `POST /internal/panel/channel-scrubbers/cancel` (`CancelChannelScrubbers`).
pub(super) async fn cancel(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for scrubber in scrubbers(call, &ids).await? {
        Changes::default()
            .status(&scrubber.status, "cancelled")
            .zero("progress", scrubber.progress)
            .set_if(scrubber.processing, "processing", false)
            .save(call, by_id(scrubber.id))
            .await?;
    }
    Ok(php_json(200, &json!({ "cancelled": ids })))
}
