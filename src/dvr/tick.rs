//! `DvrSchedulerService::tick()`: once a minute (and whenever rules change), recordings whose
//! start has come are started, those whose end has passed are stopped, and running ones the
//! proxy lost are resumed. Matching rules against the guide is the deep scan's job, not the
//! tick's.

use std::collections::HashMap;

use laravel::db::{Values, col};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

use super::recording::Recording;
use super::scheduler::{at_capacity, guest_at_limit};
use crate::jobs::{StartDvrRecording, StopDvrRecording};
use crate::models::{DvrRecordingRule, DvrSetting};
use crate::proxy::client;
use crate::support::app_time;

/// `tick()`: nothing at all without enabled rules or active recordings. Failures are logged,
/// never raised.
pub async fn tick(now: Timestamp, timezone: &TimeZone) {
    if let Err(error) = run(now, timezone).await {
        tracing::error!("DVR scheduler tick failed: {error}");
    }
}

async fn run(now: Timestamp, timezone: &TimeZone) -> laravel::Result<()> {
    let has_rules = DvrRecordingRule::query()
        .filter(col("enabled").eq(true))
        .exists()
        .await?;
    let has_active = Recording::query()
        .filter(col("status").is_in(["scheduled", "recording", "post_processing"]))
        .exists()
        .await?;
    if !has_rules && !has_active {
        return Ok(());
    }
    trigger_pending(now, timezone).await?;
    stop_expired(now).await?;
    resume_lost(now).await
}

/// `UtcDateTime::forQuery()`: an instant to the second.
fn utc(at: Timestamp) -> Timestamp {
    app_time::to_second(at)
}

/// `triggerPendingRecordings()`: scheduled recordings whose whole window already passed (the
/// scheduler didn't run in time) failed, then those due started, highest rule priority first.
/// Starts queued this tick count against each setting's and guest's free slots, so one tick
/// never starts more than there's room for.
async fn trigger_pending(now: Timestamp, timezone: &TimeZone) -> laravel::Result<()> {
    let stale = Recording::query()
        .filter(col("status").eq("scheduled") & col("scheduled_end").le(utc(now)))
        .get()
        .await?;
    for recording in &stale {
        tracing::warn!(
            recording_id = recording.id,
            scheduled_start = %recording.scheduled_start,
            scheduled_end = %recording.scheduled_end,
            "DVR: Marking stale Scheduled recording {} as Failed - window already ended",
            recording.id
        );
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(
                Values::new()
                    .set("status", "failed")
                    .set(
                        "error_message",
                        "Missed recording window - scheduler did not fire before scheduled_end.",
                    )
                    .set("updated_at", app_time::column(now, timezone)),
            )
            .await?;
        super::post_process::status_changed(recording, timezone).await?;
    }

    let mut due = Recording::query()
        .filter(col("status").eq("scheduled") & col("scheduled_start").le(utc(now)) & col("scheduled_end").gt(utc(now)))
        .order_by(col("scheduled_start").asc())
        .get()
        .await?;
    let rule_ids: Vec<i64> = due
        .iter()
        .filter_map(|recording| recording.dvr_recording_rule_id)
        .collect();
    let priorities: HashMap<i64, i16> = if rule_ids.is_empty() {
        HashMap::new()
    } else {
        DvrRecordingRule::query()
            .filter(col("id").is_in(rule_ids))
            .get()
            .await?
            .into_iter()
            .map(|rule| (rule.id, rule.priority))
            .collect()
    };
    // `sortByDesc()` is stable, so equal priorities keep the earliest start first
    let priority = |recording: &Recording| {
        recording
            .dvr_recording_rule_id
            .and_then(|id| priorities.get(&id).copied())
            .unwrap_or(0)
    };
    due.sort_by_key(|recording| std::cmp::Reverse(priority(recording)));

    let mut settings: HashMap<i64, Option<DvrSetting>> = HashMap::new();
    let mut pending_by_setting: HashMap<i64, u64> = HashMap::new();
    let mut pending_by_auth: HashMap<i64, u64> = HashMap::new();
    for recording in &due {
        let setting = match settings.get(&recording.dvr_setting_id) {
            Some(setting) => setting.clone(),
            None => {
                let setting = DvrSetting::query().find(recording.dvr_setting_id).await?;
                settings.insert(recording.dvr_setting_id, setting.clone());
                setting
            }
        };
        let Some(setting) = setting.filter(|setting| setting.enabled) else {
            continue;
        };
        let extra = pending_by_setting.get(&setting.id).copied().unwrap_or(0);
        if at_capacity(&setting, extra).await? {
            tracing::debug!(
                "DVR: Skipping trigger for recording {} - at capacity (pending_in_tick={extra})",
                recording.id
            );
            continue;
        }
        // A credential that no longer exists sets no limit
        let auth = match recording.playlist_auth_id {
            Some(id) => laravel::db::table("playlist_auths")
                .filter(col("id").eq(id))
                .exists()
                .await?
                .then_some(id),
            None => None,
        };
        let auth_extra = auth.map_or(0, |id| pending_by_auth.get(&id).copied().unwrap_or(0));
        if let Some(auth_id) = auth
            && guest_at_limit(auth_id, auth_extra).await?
        {
            tracing::debug!(
                "DVR: Skipping trigger for recording {} - guest at concurrent recording limit (pending_in_tick={auth_extra})",
                recording.id
            );
            continue;
        }
        pending_by_setting.insert(setting.id, extra + 1);
        if let Some(auth_id) = auth {
            pending_by_auth.insert(auth_id, auth_extra + 1);
        }
        tracing::info!("DVR: Triggering recording {} ({})", recording.id, recording.title);
        StartDvrRecording::queue(recording.id, false).await?;
    }
    Ok(())
}

/// `stopExpiredRecordings()`: running recordings whose end has passed, stopped.
async fn stop_expired(now: Timestamp) -> laravel::Result<()> {
    let expired = Recording::query()
        .filter(col("status").eq("recording") & col("scheduled_end").le(utc(now)))
        .get()
        .await?;
    for recording in &expired {
        tracing::info!(
            "DvrSchedulerService: Stopping expired recording {} ({})",
            recording.id,
            recording.title
        );
        StopDvrRecording::queue(recording.id).await?;
    }
    Ok(())
}

/// `resumeLostRecordings()`: running recordings the proxy has no broadcast for (it restarted
/// mid-recording) resumed, so they don't silently end up truncated. Nothing is resumed when the
/// proxy can't be asked, nor recordings that only just started or are about to end.
async fn resume_lost(now: Timestamp) -> laravel::Result<()> {
    let started_before = Timestamp::from_second(now.as_second() - 60).unwrap_or(now);
    let ending_after = Timestamp::from_second(now.as_second() + 30).unwrap_or(now);
    let candidates = Recording::query()
        .filter(
            col("status").eq("recording")
                & col("proxy_network_id").is_not_null()
                & col("actual_start").le(utc(started_before))
                & col("scheduled_end").gt(utc(ending_after)),
        )
        .get()
        .await?;
    if candidates.is_empty() {
        return Ok(());
    }
    let Some(active) = client::active_broadcast_ids().await else {
        return Ok(());
    };
    for recording in &candidates {
        if recording
            .proxy_network_id
            .as_ref()
            .is_some_and(|id| active.contains(id))
        {
            continue;
        }
        tracing::warn!(
            "DvrSchedulerService: Recording {} ({}) is missing from the proxy, resuming",
            recording.id,
            recording.title
        );
        StartDvrRecording::queue(recording.id, true).await?;
    }
    Ok(())
}
