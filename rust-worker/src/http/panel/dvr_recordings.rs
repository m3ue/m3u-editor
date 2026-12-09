//! The DVR recordings resource's actions (`App\Panel\DvrRecordings\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Call, Changes, request_job};
use crate::http::response::php_json;
use crate::jobs::PostProcessDvrRecording;
use crate::models::DvrRecording;
use crate::support::strings::falsy;

/// `PanelAction::owned()`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// The recordings `ids` names, in its order, once the user owns each (or is an admin).
async fn recordings(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<DvrRecording>> {
    call.owned_records(
        DvrRecording::query(),
        DvrRecording::id,
        DvrRecording::user_id,
        ids,
        "DvrRecording not found.",
    )
    .await
}

/// Asks the editor for the DVR job (`cancel`) of each recording.
async fn queue(job: &str, ids: &[i64]) -> laravel::Result<()> {
    for id in ids {
        request_job("dvr_recording", json!({ "action": job, "recording_id": id })).await?;
    }
    Ok(())
}

/// `POST /internal/panel/dvr-recordings/retry` (`RetryDvrRecordings`): back into
/// post-processing with the error cleared, the status change broadcast (the model's
/// `updated` hook), then the post-processing queued.
pub(super) async fn retry(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    for recording in recordings(call, &ids).await? {
        let status_changed = recording.status != "post_processing";
        Changes::default()
            .status(&recording.status, "post_processing")
            .set_if(recording.error_message.is_some(), "error_message", None::<String>)
            .save(call, DvrRecording::query().filter(DvrRecording::id.eq(recording.id)))
            .await?;
        if status_changed {
            crate::dvr::events::broadcast_status(recording.id, None, &call.timezone).await;
        }
    }
    for &recording_id in &ids {
        PostProcessDvrRecording::queue(recording_id, 0).await?;
    }
    Ok(php_json(200, &json!({ "queued": ids })))
}

/// `POST /internal/panel/dvr-recordings/cancel` (`CancelDvrRecordings`): `StopDvrRecording`.
pub(super) async fn cancel(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    recordings(call, &ids).await?;
    queue("cancel", &ids).await?;
    Ok(php_json(200, &json!({ "queued": ids })))
}

/// `POST /internal/panel/dvr-recordings/comskip` (`ReprocessDvrComskip`).
pub(super) async fn comskip(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    recordings(call, &ids).await?;
    for &recording_id in &ids {
        crate::jobs::ProcessComskipOnRecording::queue(recording_id).await?;
    }
    Ok(php_json(200, &json!({ "queued": ids })))
}

/// `POST /internal/panel/dvr-recordings/nfo` (`GenerateDvrNfos`): a recording without a
/// file (`empty($record->file_path)`) is skipped.
pub(super) async fn nfo(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let (queued, skipped): (Vec<_>, Vec<_>) = recordings(call, &ids)
        .await?
        .into_iter()
        .partition(|recording| recording.file_path.as_deref().is_some_and(|path| !falsy(path)));
    let queued: Vec<i64> = queued.iter().map(|recording| recording.id).collect();
    for &recording_id in &queued {
        crate::jobs::GenerateDvrNfo { recording_id }.dispatch().await?;
    }
    let skipped: Vec<i64> = skipped.iter().map(|recording| recording.id).collect();
    Ok(php_json(200, &json!({ "queued": queued, "skipped": skipped })))
}
