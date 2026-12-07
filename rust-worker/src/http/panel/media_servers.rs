//! The media servers resource's actions (`App\Panel\MediaServers\...`).

use laravel::db::Values;
use laravel::prelude::*;
use serde_json::json;

use super::{Call, Changes, request_job};
use crate::http::response::php_json;
use crate::models::{Category, Channel, Episode, Group, MediaServerIntegration, Season, Series};

/// `PanelAction::owned()`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// The media servers `ids` names, in its order, once the user owns each (or is an admin).
async fn integrations(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<MediaServerIntegration>> {
    call.owned(
        MediaServerIntegration::query(),
        MediaServerIntegration::id,
        MediaServerIntegration::user_id,
        ids,
        "MediaServerIntegration not found.",
    )
    .await?;
    let mut found = MediaServerIntegration::query().find_many(ids.iter().copied()).await?;
    let mut ordered = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(at) = found.iter().position(|integration| integration.id == *id) {
            ordered.push(found.swap_remove(at));
        }
    }
    Ok(ordered)
}

/// `ResetMediaServers::IDLE`: status idle, the progress and totals back to 0.
fn idle(integration: &MediaServerIntegration) -> Changes {
    Changes::default()
        .status(&integration.status, "idle")
        .set_if(integration.progress != 0, "progress", 0)
        .set_if(integration.movie_progress != 0, "movie_progress", 0)
        .set_if(integration.series_progress != 0, "series_progress", 0)
        .set_if(integration.total_movies != 0, "total_movies", 0)
        .set_if(integration.total_series != 0, "total_series", 0)
}

/// `POST /internal/panel/media-servers/sync` (`SyncMediaServers`).
pub(super) async fn sync(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        Changes::default()
            .status(&integration.status, "processing")
            .set_if(integration.progress != 0, "progress", 0)
            .set_if(integration.movie_progress != 0, "movie_progress", 0)
            .set_if(integration.series_progress != 0, "series_progress", 0)
            .save(call, by_id(integration.id))
            .await?;
        request_job("sync_media_server", json!({ "integration_id": integration.id })).await?;
    }
    Ok(php_json(200, &json!({ "syncing": ids })))
}

/// `POST /internal/panel/media-servers/reset` (`ResetMediaServers`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        idle(&integration).save(call, by_id(integration.id)).await?;
    }
    Ok(php_json(200, &json!({ "reset": ids })))
}

/// `POST /internal/panel/media-servers/flush` (`FlushMediaServerLibraries`): the playlist's
/// library goes, with its channels and groups that aren't custom, then a fresh sync.
pub(super) async fn flush(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        if let Some(playlist) = integration.playlist_id {
            Episode::query()
                .filter(Episode::playlist_id.eq(playlist))
                .delete()
                .await?;
            Season::query()
                .filter(Season::playlist_id.eq(playlist))
                .delete()
                .await?;
            Series::query()
                .filter(Series::playlist_id.eq(playlist))
                .delete()
                .await?;
            Category::query()
                .filter(Category::playlist_id.eq(playlist))
                .delete()
                .await?;
            Channel::query()
                .filter(Channel::playlist_id.eq(playlist) & Channel::is_custom.eq(false))
                .delete()
                .await?;
            // `Group` soft-deletes: Eloquent's query `delete()` stamps `deleted_at` (and
            // `updated_at`) on the rows not already trashed
            let now = call.fresh_timestamp();
            Group::query()
                .filter(Group::playlist_id.eq(playlist) & Group::custom.eq(false) & Group::deleted_at.is_null())
                .update_values(Values::default().set("deleted_at", now).set("updated_at", now))
                .await?;
        }
        idle(&integration)
            .set_if(
                integration.sync_stats.is_some(),
                "sync_stats",
                laravel::db::raw!("null"),
            )
            .save(call, by_id(integration.id))
            .await?;
        request_job("sync_media_server", json!({ "integration_id": integration.id })).await?;
    }
    Ok(php_json(200, &json!({ "flushed": ids })))
}

fn by_id(id: i64) -> laravel::db::Builder<MediaServerIntegration> {
    MediaServerIntegration::query().filter(MediaServerIntegration::id.eq(id))
}
