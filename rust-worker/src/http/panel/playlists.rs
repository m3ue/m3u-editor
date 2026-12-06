//! The Playlists resource's actions (`App\Panel\Playlists\...`).

use laravel::db::{self, Values, col};
use laravel::model::update;
use laravel::prelude::*;
use serde::Serialize;
use serde_json::{Value, json};

use super::{Call, distinct_ids, refusal};
use crate::http::response::php_json;
use crate::jobs::DuplicatePlaylist;
use crate::models::{MediaServerIntegration, Playlist, SyncRun};
use crate::playlist::duplicate::Options as DuplicateOptions;
use crate::playlist::sync_pipeline::{self, Started};
use crate::playlist::sync_reset;
use crate::support::callbacks;
use crate::support::settings::GeneralSettings;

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

/// `ProcessPlaylists::MEDIA_SERVER_SOURCES`.
const MEDIA_SERVER_SOURCES: [&str; 4] = ["emby", "jellyfin", "plex", "aiostreams"];

/// Work the editor's jobs still do (`App\Jobs\RustWorker\PanelJobRequested`).
async fn request_job(job: &str, data: Value) -> laravel::Result<()> {
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\PanelJobRequested@handle",
        json!({ "job": job, "data": data }),
    )
    .await
}

/// `$playlist->update([...])` of the columns that changed (`status` to processing, each
/// listed progress column and `resync_attempt` to 0), touching `updated_at` only then. An
/// uncast progress column compares as PHP's float text, so only 0 is unchanged.
async fn start_processing(
    call: &Call<'_>,
    playlist: &Playlist,
    progress_columns: &[&str],
    resync_attempt: Option<i16>,
) -> laravel::Result<()> {
    let mut values = Values::new();
    let mut dirty = false;
    if playlist.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    for column in progress_columns {
        let current = match *column {
            "progress" => playlist.progress,
            "vod_progress" => playlist.vod_progress,
            _ => playlist.series_progress,
        };
        if current != 0.0 {
            values = values.set(*column, 0.0);
            dirty = true;
        }
    }
    if resync_attempt.is_some_and(|attempt| attempt != 0) {
        values = values.set("resync_attempt", 0);
        dirty = true;
    }
    if dirty {
        Playlist::query()
            .filter(Playlist::id.eq(playlist.id))
            .update_values(values.set("updated_at", call.fresh_timestamp()))
            .await?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Processing {
    processing: Vec<i64>,
    media_server: Vec<i64>,
}

/// `POST /internal/panel/playlists/process` (`ProcessPlaylists`).
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let playlists = match playlists(call).await? {
        Ok(playlists) => playlists,
        Err(response) => return Ok(response),
    };
    let mut answer = Processing {
        processing: Vec::new(),
        media_server: Vec::new(),
    };
    for playlist in playlists {
        let (source_type, resync_attempt) = db::table("playlists")
            .select(["source_type", "resync_attempt"])
            .filter(col("id").eq(playlist.id))
            .first::<(Option<String>, i16)>()
            .await?
            .unwrap_or((None, 0));
        if source_type
            .as_deref()
            .is_some_and(|source| MEDIA_SERVER_SOURCES.contains(&source))
        {
            let integration = MediaServerIntegration::query()
                .filter(col("playlist_id").eq(playlist.id))
                .first()
                .await?;
            if let Some(integration) = integration {
                request_job("sync_media_server", json!({ "integration_id": integration.id })).await?;
                answer.media_server.push(playlist.id);
                continue;
            }
        }

        start_processing(call, &playlist, &["progress", "vod_progress"], Some(resync_attempt)).await?;
        // `$playlist->updated_at` after the update above
        let updated_at = Playlist::query()
            .filter(Playlist::id.eq(playlist.id))
            .value(Playlist::updated_at)
            .await?
            .flatten();
        let started = Started {
            playlist_id: playlist.id,
            user_id: playlist.user_id,
            updated_at,
            trigger: "filament_refresh",
        };
        let sync_run_id = sync_pipeline::start_import(&started, call.fresh_timestamp()).await?;
        request_job(
            "process_m3u_import",
            json!({ "playlist_id": playlist.id, "sync_run_id": sync_run_id }),
        )
        .await?;
        answer.processing.push(playlist.id);
    }
    Ok(php_json(200, &answer))
}

#[derive(Serialize)]
struct Fetching {
    processing: Vec<i64>,
}

/// `['overwrite_existing' => ['sometimes', 'boolean']]` for a JSON boolean (absent is
/// false); `None` for anything else, the validator's to read.
fn overwrite_existing(call: &Call<'_>) -> Option<bool> {
    match call.input.get("overwrite_existing") {
        None => Some(false),
        Some(Value::Bool(overwrite)) => Some(*overwrite),
        Some(_) => None,
    }
}

/// A metadata fetch: the playlists set processing, then the editor's job for each.
async fn fetch_metadata(call: &Call<'_>, progress_column: &str, job: &str) -> laravel::Result<Response> {
    let Some(overwrite) = overwrite_existing(call) else {
        return Ok(super::editor(call.request));
    };
    let playlists = match playlists(call).await? {
        Ok(playlists) => playlists,
        Err(response) => return Ok(response),
    };
    let mut processing = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        start_processing(call, &playlist, &[progress_column], None).await?;
        request_job(
            job,
            json!({ "playlist_id": playlist.id, "overwrite_existing": overwrite }),
        )
        .await?;
        processing.push(playlist.id);
    }
    Ok(php_json(200, &Fetching { processing }))
}

/// `POST /internal/panel/playlists/process-series` (`ProcessPlaylistSeries`).
pub(super) async fn process_series(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, "series_progress", "process_series").await
}

/// `POST /internal/panel/playlists/process-vod` (`ProcessPlaylistVod`).
pub(super) async fn process_vod(call: &Call<'_>) -> laravel::Result<Response> {
    fetch_metadata(call, "progress", "process_vod").await
}

#[derive(Serialize)]
struct Duplicating {
    duplicating: i64,
}

/// `POST /internal/panel/playlists/duplicate` (`DuplicatePlaylists`): the Rust worker's copy
/// queued straight away, as the editor's `DuplicatePlaylist` job would queue it.
pub(super) async fn duplicate(call: &Call<'_>) -> laravel::Result<Response> {
    // `required|string`, for text `TrimStrings` leaves as it is
    let name = match call.input.get("name") {
        Some(Value::String(name)) if !name.is_empty() && name.trim() == name => name.clone(),
        _ => return Ok(super::editor(call.request)),
    };
    let playlists = match playlists(call).await? {
        Ok(playlists) => playlists,
        Err(response) => return Ok(response),
    };
    let Some(playlist) = playlists.into_iter().next() else {
        return Ok(super::editor(call.request));
    };
    DuplicatePlaylist {
        options: DuplicateOptions {
            playlist_id: playlist.id,
            name,
        },
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "playlist_id": playlist.id }),
    }
    .dispatch()
    .await?;
    Ok(php_json(
        200,
        &Duplicating {
            duplicating: playlist.id,
        },
    ))
}
