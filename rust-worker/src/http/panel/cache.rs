//! The cache actions of the VOD, Series and Episodes pages (`App\Panel\Cache\...`). The
//! downloads, and Radarr/Sonarr, are still queued by the editor's CachedContentDispatchService.

use laravel::prelude::*;

use super::{Call, hand_back};
use crate::models::{Channel, Episode, Series};

/// `CacheNow`: one VOD channel (`vod`) or episode (`episode`).
#[laravel::input]
#[validate(anyone)]
struct One {
    #[serde(rename = "type")]
    #[validate(required, one_of("vod", "episode"))]
    kind: String,
    #[validate(required)]
    id: i64,
}

/// `cache/now` (`CacheNow`): queues the item's cache once it's the user's.
pub(super) async fn now(call: &Call<'_>) -> laravel::Result<Response> {
    let input: One = call.input().await?;
    let ids = [input.id];
    owned(call, &input.kind, &ids).await?;
    call.queue().await
}

/// `QueueCacheDownloads`: VOD channels (`vod`), episodes (`episodes`) or series (`series`, of
/// which only `seasons` when given).
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[serde(rename = "type")]
    #[validate(required, one_of("vod", "episodes", "series"))]
    kind: String,
    #[validate(min_items(1), distinct)]
    seasons: Option<Vec<i64>>,
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `cache/queue` (`QueueCacheDownloads`): queues the selection's caches once it's the user's.
pub(super) async fn queue(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Selection = call.input().await?;
    // `prohibited_unless:type,series`
    if input.seasons.is_some() && input.kind != "series" {
        return Err(hand_back());
    }
    owned(call, &input.kind, &input.ids).await?;
    call.queue().await
}

/// `PanelAction::owned()` for the model `kind` names.
async fn owned(call: &Call<'_>, kind: &str, ids: &[i64]) -> laravel::Result<()> {
    match kind {
        "vod" => {
            let channels = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
            call.owned(channels, Channel::id, Channel::user_id, ids, "Channel not found.")
                .await
        }
        "series" => {
            call.owned(Series::query(), Series::id, Series::user_id, ids, "Series not found.")
                .await
        }
        _ => {
            let episodes = Episode::query().filter(Episode::is_aio_failover_clone.eq(false));
            call.owned(episodes, Episode::id, Episode::user_id, ids, "Episode not found.")
                .await
        }
    }
}
