//! The Playlist Viewers resource's actions (`App\Panel\PlaylistViewers\...`): viewers of the
//! user's own playlists only, as the resource lists them (admins included).

use std::collections::HashMap;

use laravel::db::{self, Values, col};
use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::models::{PlaylistViewer, ViewerWatchProgress};
use crate::playlist::output::Kind;

/// `ids`, `['required', 'array', 'min:1']` of `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `MarkWatchProgress`: `watched` is `['required', 'boolean']`.
#[laravel::input]
#[validate(anyone)]
struct Mark {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, Boolean)]
    watched: bool,
}

/// `OwnsViewers::ownViewers()`: each viewer belongs to one of the user's playlists; a missing
/// one is a 404, another user's a 403, the first in order deciding.
async fn own_viewers(call: &Call<'_>, viewer_ids: &[i64]) -> laravel::Result<()> {
    let viewers: HashMap<i64, PlaylistViewer> = PlaylistViewer::query()
        .find_many(viewer_ids.iter().copied())
        .await?
        .into_iter()
        .map(|viewer| (viewer.id, viewer))
        .collect();
    for id in viewer_ids {
        let Some(viewer) = viewers.get(id) else {
            return Err(laravel::abort_with(404, "PlaylistViewer not found."));
        };
        let owner = match Kind::from_morph(&viewer.viewerable_type) {
            Some(kind) => {
                db::table(kind.table())
                    .filter(col("id").eq(viewer.viewerable_id))
                    .value::<i64>("user_id")
                    .await?
            }
            None => None,
        };
        if owner != Some(call.user.id) {
            return Err(laravel::abort_with(403, "This action is unauthorized."));
        }
    }
    Ok(())
}

/// `POST /internal/panel/playlist-viewers/clear-progress` (`ClearViewerWatchProgress`).
pub(super) async fn clear_progress(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    own_viewers(call, &ids).await?;
    ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::playlist_viewer_id.is_in(ids.iter().copied()))
        .delete()
        .await?;
    Ok(php_json(200, &json!({ "cleared": ids })))
}

/// `POST /internal/panel/watch-progress/mark` (`MarkWatchProgress`): watched completes each
/// entry at its duration (`COALESCE(duration_seconds, position_seconds)`, as two updates since
/// the builder has no `COALESCE`), unwatched restarts it.
pub(super) async fn mark(call: &Call<'_>) -> laravel::Result<Response> {
    let Mark { ids, watched } = call.input().await?;
    let viewers: HashMap<i64, i64> = ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.is_in(ids.iter().copied()))
        .get()
        .await?
        .into_iter()
        .map(|progress| (progress.id, progress.playlist_viewer_id))
        .collect();
    let mut viewer_ids = Vec::new();
    for id in &ids {
        let Some(&viewer) = viewers.get(id) else {
            return Err(laravel::abort_with(404, "ViewerWatchProgress not found."));
        };
        if !viewer_ids.contains(&viewer) {
            viewer_ids.push(viewer);
        }
    }
    own_viewers(call, &viewer_ids).await?;

    let now = call.fresh_timestamp();
    let selected = || ViewerWatchProgress::query().filter(ViewerWatchProgress::id.is_in(ids.iter().copied()));
    if watched {
        selected()
            .filter(ViewerWatchProgress::duration_seconds.is_not_null())
            .update_values(
                Values::new()
                    .set("completed", true)
                    .set("position_seconds", col("duration_seconds"))
                    .set("updated_at", now),
            )
            .await?;
        selected()
            .filter(ViewerWatchProgress::duration_seconds.is_null())
            .update_values(Values::new().set("completed", true).set("updated_at", now))
            .await?;
    } else {
        selected()
            .update_values(
                Values::new()
                    .set("completed", false)
                    .set("position_seconds", 0)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(php_json(200, &json!({ "marked": ids })))
}
