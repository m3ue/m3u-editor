//! The Playlists resource's actions (`App\Panel\Playlists\...`).

use laravel::db::col;
use laravel::model::update;
use laravel::prelude::*;
use serde::Serialize;
use serde_json::json;

use super::{Call, distinct_ids, refusal};
use crate::http::response::php_json;
use crate::models::{Playlist, SyncRun};
use crate::playlist::sync_reset;

#[derive(Serialize)]
struct Reset {
    reset: Vec<i64>,
}

/// `LoadsPlaylists::playlists()`: the playlists `ids` names, in its order, each one the user
/// may update. `Err` is the response to send instead (the first missing or refused one).
async fn playlists(call: &Call<'_>) -> laravel::Result<Result<Vec<Playlist>, Response>> {
    let Some(ids) = distinct_ids(&call.input, "ids") else {
        return Ok(Err(super::editor(call.request)));
    };
    let mut found = Playlist::query().filter(Playlist::id.is_in(ids.clone())).get().await?;
    let mut playlists = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(at) = found.iter().position(|playlist| playlist.id == id) else {
            return Ok(Err(refusal(404, "Playlist not found.")));
        };
        let playlist = found.swap_remove(at);
        if !call.user.may_update(playlist.user_id) {
            return Ok(Err(refusal(403, "This action is unauthorized.")));
        }
        playlists.push(playlist);
    }
    Ok(Ok(playlists))
}

/// `SyncPipelineService::cancelActiveRuns()`: the reset is recorded (so queued work stops),
/// and the playlist's running sync runs are cancelled.
async fn cancel_active_runs(call: &Call<'_>, playlist_id: i64) -> laravel::Result<()> {
    sync_reset::record_reset("Playlist", playlist_id).await?;
    let now = call.fresh_timestamp();
    update!(SyncRun::query().filter(col("playlist_id").eq(playlist_id) & col("status").eq("running")) {
        status: "cancelled".to_owned(),
        finished_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// The processing flags, all off. The array cast never finds them equal to what's stored
/// (jsonb orders keys by length), so Eloquent always writes them and touches `updated_at`.
fn idle() -> serde_json::Value {
    json!({"live_processing": false, "vod_processing": false, "series_processing": false})
}

/// `POST /internal/panel/playlists/reset` (`ResetPlaylists`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let playlists = match playlists(call).await? {
        Ok(playlists) => playlists,
        Err(response) => return Ok(response),
    };
    let mut ids = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        cancel_active_runs(call, playlist.id).await?;
        let now = call.fresh_timestamp();
        update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
            status: "pending".to_owned(),
            processing: Some(idle()),
            progress: 0.0,
            series_progress: 0.0,
            vod_progress: 0.0,
            channels: 0,
            synced: None,
            errors: None,
            updated_at: Some(now),
        })
        .await?;
        ids.push(playlist.id);
    }
    Ok(php_json(200, &Reset { reset: ids }))
}

/// `POST /internal/panel/playlists/reset-processing` (`ResetPlaylistProcessing`).
pub(super) async fn reset_processing(call: &Call<'_>) -> laravel::Result<Response> {
    let playlists = match playlists(call).await? {
        Ok(playlists) => playlists,
        Err(response) => return Ok(response),
    };
    let mut ids = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        cancel_active_runs(call, playlist.id).await?;
        let now = call.fresh_timestamp();
        update!(Playlist::query().filter(Playlist::id.eq(playlist.id)) {
            processing: Some(idle()),
            updated_at: Some(now),
        })
        .await?;
        ids.push(playlist.id);
    }
    Ok(php_json(200, &Reset { reset: ids }))
}
