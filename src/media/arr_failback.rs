//! `SweepArrCacheFailback` (every ten minutes): `ArrCacheFailbackService::sweep()`.
//!
//! Hands arr-sourced cache requests (`source = 'arr'`) back to the provider when the Arr can't
//! deliver, and drops the rows it did deliver. Each integration with "Fail back to the
//! provider" is health checked and its queue read once, then per row:
//!
//! - in the queue and failed: fall back now;
//! - in the queue and downloading or importing: wait, however long it takes;
//! - in the queue but stuck (import blocked, needs manual interaction): fall back after the
//!   deadline;
//! - the Arr has the file: drop the row (playback finds the title on the media server);
//! - otherwise (never grabbed, or grabbed and gone): fall back after the deadline.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};
use serde_json::{Value, json};

use super::arr::{Arr, EpisodeStatus};
use crate::jobs::DownloadCachedContentFile;
use crate::media::cached_content_attempt::Attempt;
use crate::models::{ArrIntegration, CachedContentFile};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// How long an Arr has to deliver a title before the provider is used.
pub const DEADLINE_HOURS: i64 = 24;

/// Queue states where the Arr is still making progress on its own.
const ACTIVE_QUEUE_STATES: [&str; 4] = ["downloading", "importPending", "importing", "imported"];

/// `sweep()`.
pub async fn sweep() -> laravel::Result<()> {
    let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    release_untracked().await?;
    let integrations = ArrIntegration::query()
        .filter(
            failback_on()
                & ArrIntegration::id.is_in(
                    db::table("cached_content_files")
                        .select(["arr_integration_id"])
                        .filter(col("source").eq("arr")),
                ),
        )
        .order_by(ArrIntegration::id.asc())
        .get()
        .await?;
    for integration in &integrations {
        // One bad integration must never stop the sweep
        if let Err(error) = sweep_integration(integration, now).await {
            tracing::warn!(
                integration_id = integration.id,
                "ArrCacheFailback: integration sweep failed: {error}"
            );
        }
    }
    Ok(())
}

fn failback_on() -> db::Condition {
    ArrIntegration::enabled.eq(true) & ArrIntegration::cache_enabled.eq(true) & ArrIntegration::cache_failback.eq(true)
}

fn arr_tracked() -> db::Condition {
    CachedContentFile::source.eq("arr")
}

/// `releaseUntracked()`: stop tracking rows whose integration was deleted, disabled, or no
/// longer has caching and failback on. The Arr request stands; nothing falls back.
async fn release_untracked() -> laravel::Result<u64> {
    CachedContentFile::query()
        .filter(
            arr_tracked()
                & (CachedContentFile::arr_integration_id.is_null()
                    | CachedContentFile::arr_integration_id
                        .is_not_in(db::table("arr_integrations").select(["id"]).filter(failback_on()))),
        )
        .delete()
        .await
}

async fn sweep_integration(integration: &ArrIntegration, now: Timestamp) -> laravel::Result<()> {
    let arr = Arr::make(integration)?;
    // The queue and library reads take an error status for "nothing there", so the health
    // check is what keeps a broken Arr from reading as "never grabbed"
    if let Err(error) = arr.test_connection().await {
        tracing::warn!(
            integration_id = integration.id,
            "ArrCacheFailback: arr unreachable, skipping sweep: {error}"
        );
        return Ok(());
    }
    let queue = arr.queue().await?;
    let mut series_files = HashMap::new();
    let rows = CachedContentFile::query()
        .filter(CachedContentFile::arr_integration_id.eq(integration.id) & arr_tracked())
        .order_by(CachedContentFile::id.asc())
        .get()
        .await?;
    for row in &rows {
        if let Err(error) = sweep_row(&arr, row, &queue, &mut series_files, now).await {
            tracing::warn!(
                row_id = row.id,
                integration_id = integration.id,
                "ArrCacheFailback: row evaluation failed: {error}"
            );
        }
    }
    Ok(())
}

async fn sweep_row(
    arr: &Arr<'_>,
    row: &CachedContentFile,
    queue: &[Value],
    series_files: &mut HashMap<i64, EpisodeStatus>,
    now: Timestamp,
) -> laravel::Result<()> {
    if let Some(record) = queue.iter().find(|record| matches_queue_record(row, record)) {
        let state = record
            .get("trackedDownloadState")
            .map(php::to_string)
            .unwrap_or_default();
        let failed = record.get("status") == Some(&json!("failed")) || state == "failedPending" || state == "failed";
        let stuck = !ACTIVE_QUEUE_STATES.contains(&state.as_str()) && deadline_passed(row, now);
        if failed || stuck {
            fall_back(row, now).await?;
        }
        return Ok(());
    }
    if arr_has_file(arr, row, series_files).await? {
        CachedContentFile::query()
            .filter(CachedContentFile::id.eq(row.id) & arr_tracked())
            .delete()
            .await?;
        return Ok(());
    }
    if deadline_passed(row, now) {
        fall_back(row, now).await?;
    }
    Ok(())
}

/// PHP's `(int)` of an id column (a string that may be null).
fn int(value: Option<&str>) -> i64 {
    value.map_or(0, |value| php::int(&json!(value)))
}

fn record_int(record: &Value, key: &str, default: i64) -> i64 {
    record
        .get(key)
        .filter(|value| !value.is_null())
        .map_or(default, php::int)
}

/// `matchesQueueRecord()`.
fn matches_queue_record(row: &CachedContentFile, record: &Value) -> bool {
    if row.content_type == "movie" {
        return record_int(record, "externalId", 0) == int(row.tmdb_id.as_deref());
    }
    record_int(record, "externalId", 0) == int(row.tvdb_id.as_deref())
        && record_int(record, "seasonNumber", -1) == i64::from(row.season_number.unwrap_or(0))
        && record_int(record, "episodeNumber", -1) == i64::from(row.episode_number.unwrap_or(0))
}

/// `arrHasFile()`: Radarr's `hasFile`, or the episode's in Sonarr (each series read once per
/// sweep).
async fn arr_has_file(
    arr: &Arr<'_>,
    row: &CachedContentFile,
    series_files: &mut HashMap<i64, EpisodeStatus>,
) -> laravel::Result<bool> {
    if row.content_type == "movie" {
        let exists = arr.check_exists(int(row.tmdb_id.as_deref())).await?;
        return Ok(exists.is_some_and(|exists| exists.has_file));
    }
    let tvdb_id = int(row.tvdb_id.as_deref());
    let files = match series_files.entry(tvdb_id) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(match arr.check_exists(tvdb_id).await? {
            Some(series) => arr.episode_status(series.id).await?,
            None => EpisodeStatus::new(),
        }),
    };
    let season = i64::from(row.season_number.unwrap_or(0));
    let episode = i64::from(row.episode_number.unwrap_or(0));
    Ok(files
        .get(&season)
        .and_then(|episodes| episodes.get(&episode))
        .copied()
        .unwrap_or(false))
}

/// `deadlinePassed()`, on the wall clock the editor writes `arr_requested_at` in.
fn deadline_passed(row: &CachedContentFile, now: Timestamp) -> bool {
    let deadline = now - DEADLINE_HOURS.hours();
    row.arr_requested_at.is_some_and(|requested_at| requested_at < deadline)
}

/// `fallBack()`: switch a tracked row to a provider download and unmonitor the title in the
/// Arr. False when another sweep, a cancel or a Cache Now got there first.
pub async fn fall_back(row: &CachedContentFile, now: Timestamp) -> laravel::Result<bool> {
    // The builder's update, for the conditional switch on `source` in one statement
    let switched = db::table("cached_content_files")
        .filter(col("id").eq(row.id) & col("source").eq("arr"))
        .update(
            Values::new()
                .set("source", "provider")
                .set("status", "pending")
                .set("last_error_message", Option::<String>::None)
                .set("updated_at", now),
        )
        .await?;
    if switched != 1 {
        return Ok(false);
    }
    DownloadCachedContentFile::queue(Attempt::first(row.id), 0).await?;
    unmonitor(row).await;
    Ok(true)
}

/// `unmonitor()`: stop the Arr looking for the title, its library files untouched. Failures
/// are logged: the row is already handled.
pub async fn unmonitor(row: &CachedContentFile) {
    if let Err(error) = try_unmonitor(row).await {
        tracing::warn!(row_id = row.id, "ArrCacheFailback: unmonitor failed: {error}");
    }
}

async fn try_unmonitor(row: &CachedContentFile) -> laravel::Result<()> {
    let Some(integration_id) = row.arr_integration_id else {
        return Ok(());
    };
    let Some(integration) = ArrIntegration::find(integration_id).await? else {
        return Ok(());
    };
    let arr = Arr::make(&integration)?;
    if row.content_type == "movie" {
        if let Some(movie) = arr.check_exists(int(row.tmdb_id.as_deref())).await? {
            arr.unmonitor_movie(movie.id).await;
        }
        return Ok(());
    }
    if let Some(series) = arr.check_exists(int(row.tvdb_id.as_deref())).await? {
        arr.unmonitor_episode(
            series.id,
            i64::from(row.season_number.unwrap_or(0)),
            i64::from(row.episode_number.unwrap_or(0)),
        )
        .await;
    }
    Ok(())
}
