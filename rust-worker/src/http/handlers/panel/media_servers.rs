//! The media servers resource's actions (`App\Panel\MediaServers\...`).

use laravel::prelude::*;
use serde_json::json;

use super::Call;
use crate::http::response::php_json;
use crate::media::server_actions;
use crate::models::MediaServerIntegration;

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
    call.owned_records(
        MediaServerIntegration::query(),
        MediaServerIntegration::id,
        MediaServerIntegration::user_id,
        ids,
        "MediaServerIntegration not found.",
    )
    .await
}

/// `POST /internal/panel/media-servers/sync` (`SyncMediaServers`).
pub(super) async fn sync(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        server_actions::sync(&integration, call.fresh_timestamp()).await?;
    }
    Ok(php_json(200, &json!({ "syncing": ids })))
}

/// `POST /internal/panel/media-servers/reset` (`ResetMediaServers`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        server_actions::reset(&integration, call.fresh_timestamp()).await?;
    }
    Ok(php_json(200, &json!({ "reset": ids })))
}

/// `POST /internal/panel/media-servers/flush` (`FlushMediaServerLibraries`): the playlist's
/// library goes, with its channels and groups that aren't custom, then a fresh sync.
pub(super) async fn flush(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for integration in integrations(call, &ids).await? {
        server_actions::flush(&integration, call.fresh_timestamp()).await?;
    }
    Ok(php_json(200, &json!({ "flushed": ids })))
}
