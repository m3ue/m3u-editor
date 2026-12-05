//! `DvrCallbackController`: m3u-proxy reports a DVR broadcast ended (cleanly, stopped, or
//! failed), so the recording moves on to post-processing or fails.

use laravel::db::sqlx::Row as _;
use laravel::prelude::*;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::proxy_callback::{Callback, guard};
use super::response::{editor, php_json};
use crate::models::{DvrRecording, DvrRecordingRule};
use crate::playlist::output::channels::Sql;
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, callbacks};

pub(super) fn routes(router: &mut Router) {
    router.post("/api/dvr/callback", handle);
}

async fn handle(request: Request) -> laravel::Result<Response> {
    if let Some(response) = guard(&request, Callback::Dvr).await {
        return Ok(response);
    }
    let input = super::xtream::input(&request);
    let network_id = input
        .get("network_id")
        .filter(|value| php::truthy(value))
        .map(php::to_string);
    let event = input
        .get("event")
        .filter(|value| php::truthy(value))
        .map(php::to_string);
    let data = match input.get("data") {
        Some(Value::Object(data)) => data.clone(),
        _ => Map::new(),
    };
    let (Some(network_id), Some(event)) = (network_id, event) else {
        return Ok(php_json(422, &json!({ "error": "Missing network_id or event" })));
    };

    // `recording_db_id` from the stream's metadata, else the proxy network id or uuid
    let mut recording = None;
    if let Some(id) = data.get("recording_db_id").filter(|value| php::truthy(value)) {
        let Some(id) = id.as_i64().or_else(|| id.as_str().and_then(|text| text.parse().ok())) else {
            // Not an id the bigint column takes: the editor's query fails
            return Ok(editor(&request));
        };
        recording = DvrRecording::query().find(id).await?;
    }
    if recording.is_none() {
        // `uuid` is a Postgres uuid, so a network id that isn't one fails the query, as in PHP
        let mut sql = Sql::default();
        sql.push("select id from dvr_recordings where proxy_network_id = ")
            .text(network_id.clone())
            .push(" or uuid = cast(")
            .text(network_id.clone())
            .push(" as uuid) limit 1");
        let rows = match sql.fetch_all().await {
            Ok(rows) => rows,
            Err(_) => return Ok(editor(&request)),
        };
        if let Some(row) = rows.first() {
            recording = DvrRecording::query().find(row.try_get::<i64, _>("id")?).await?;
        }
    }
    let Some(recording) = recording else {
        tracing::warn!(network_id, event, "DVR callback: recording not found");
        // Acknowledged so the proxy doesn't retry
        return Ok(php_json(
            200,
            &json!({ "status": "ignored", "reason": "recording not found" }),
        ));
    };
    tracing::info!(recording_id = recording.id, event, "DVR callback received");

    let timezone = GeneralSettings::load().await?.timezone();
    match event.as_str() {
        "programme_ended" | "recording_stopped" => recording_stopped(&recording, &timezone).await,
        "broadcast_failed" => broadcast_failed(&recording, &data, &timezone).await,
        _ => Ok(php_json(
            200,
            &json!({ "status": "ignored", "reason": format!("unhandled event: {event}") }),
        )),
    }
}

/// `now()` for the `actual_end` (`timestamptz`) and `updated_at` (wall clock) columns.
fn timestamps(timezone: &TimeZone) -> (String, String) {
    let utc = app_time::instant()
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S+00:00")
        .to_string();
    let wall = app_time::to_second(app_time::now(timezone))
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    (utc, wall)
}

/// `handleRecordingStopped()`: into post-processing (stamping the end unless something
/// already did), and the editor post-processes it.
async fn recording_stopped(recording: &DvrRecording, timezone: &TimeZone) -> laravel::Result<Response> {
    if !matches!(recording.status.as_str(), "recording" | "scheduled" | "post_processing") {
        return Ok(php_json(
            200,
            &json!({ "status": "ignored", "reason": "not in recording state" }),
        ));
    }
    let status_changed = recording.status != "post_processing";
    let stamp_end = recording.actual_end.is_none();
    // Eloquent's `update()` saves only a changed row
    if status_changed || stamp_end {
        let (utc, wall) = timestamps(timezone);
        let mut sql = Sql::default();
        sql.push("update dvr_recordings set status = 'post_processing', ");
        if stamp_end {
            sql.push("actual_end = cast(").text(utc).push(" as timestamptz), ");
        }
        sql.push("updated_at = cast(")
            .text(wall)
            .push(" as timestamp) where id = ")
            .int(recording.id);
        sql.fetch_all().await?;
        if status_changed {
            crate::dvr::events::broadcast_status(recording.id, None, timezone).await;
        }
    }
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingStopped@handle",
        json!({ "recording_id": recording.id, "failed": false }),
    )
    .await?;
    tracing::info!(recording_id = recording.id, "DVR callback: dispatched post-processing");
    Ok(php_json(200, &json!({ "status": "ok" })))
}

/// `handleBroadcastFailed()`: the recording fails (unless it already finished), its spent
/// one-shot rule goes, and the TV app hears about it.
async fn broadcast_failed(
    recording: &DvrRecording,
    data: &Map<String, Value>,
    timezone: &TimeZone,
) -> laravel::Result<Response> {
    if matches!(recording.status.as_str(), "completed" | "cancelled") {
        return Ok(php_json(
            200,
            &json!({ "status": "ignored", "reason": "already in terminal state" }),
        ));
    }
    let error = data
        .get("error")
        .filter(|value| !value.is_null())
        .map_or_else(|| "Proxy broadcast failed".to_owned(), php::to_string);
    let (utc, wall) = timestamps(timezone);
    let mut sql = Sql::default();
    sql.push("update dvr_recordings set status = 'failed', actual_end = cast(")
        .text(utc)
        .push(" as timestamptz), proxy_network_id = null, error_message = ")
        .text(error.clone())
        .push(", updated_at = cast(")
        .text(wall)
        .push(" as timestamp) where id = ")
        .int(recording.id);
    sql.fetch_all().await?;
    if recording.status != "failed" {
        crate::dvr::events::broadcast_status(recording.id, None, timezone).await;
        // The `updated` hook: a failed recording's spent one-shot rule goes
        if let Some(rule) = match recording.dvr_recording_rule_id {
            Some(id) => DvrRecordingRule::query().find(id).await?,
            None => None,
        } && matches!(rule.r#type.as_str(), "once" | "manual")
        {
            DvrRecordingRule::query()
                .filter(DvrRecordingRule::id.eq(rule.id))
                .delete()
                .await?;
        }
    }
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\DvrRecordingStopped@handle",
        json!({ "recording_id": recording.id, "failed": true }),
    )
    .await?;
    tracing::error!(recording_id = recording.id, error, "DVR callback: broadcast failed");
    Ok(php_json(200, &json!({ "status": "ok" })))
}
