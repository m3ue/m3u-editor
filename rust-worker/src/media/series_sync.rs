//! The sync pipeline's Series Metadata phase: `ProcessM3uImportSeries` and
//! `ProcessM3uImportSeriesEpisodes::fetchPlaylist()` start it (the playlist's eligible series,
//! for `playlist.fetch-series-metadata`), and `SeriesMetadataFetched` with
//! `CheckSeriesImportProgress` (or the batch's `failed()`) finish it. Runs outside the pipeline
//! (the fetch actions, a manual sync) still finish in the editor.

use laravel::db::Values;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::jobs::{CompleteSyncPhase, FetchSeriesMetadata};
use crate::media::series_metadata::{self, Options, Outcome};
use crate::models::{Playlist, SyncRun, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::playlist::{sync_pipeline, xtream_connection};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php, strings};

/// `ProcessM3uImportSeriesEpisodes::BATCH_SIZE`.
const BATCH_SIZE: usize = 100;
/// `CheckSeriesImportProgress::JOBS_PER_CHAIN`.
const JOBS_PER_CHAIN: usize = 10;

/// `ProcessM3uImportSeries(force: true)` for a sync run, then its bulk
/// `ProcessM3uImportSeriesEpisodes::fetchPlaylist()`: the playlist's eligible series, fetched by
/// the worker; with none, the phase finishes straight away.
pub async fn start(playlist: &Playlist, sync_run_id: i64, timezone_name: Option<String>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    set_status(playlist.id, Status::Processing, &timezone).await?;

    let (preserve_series_metadata, sync_stream_files) = series_columns(playlist.id).await?;
    let mut options = Options {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        total: 0,
        xtream: None,
        rate_limited: false,
        preserve_series_metadata,
        overwrite_existing: false,
        // A pipeline sync run aborts on the first series it could not fetch
        abort_on_failure: true,
        throttle: xtream_connection::provider_throttle(&settings),
        series_ids: None,
        refresh: false,
        prefer_tmdb: false,
    };
    options.total = series_metadata::eligible_series(&options).count().await? as usize;
    if options.total == 0 {
        tracing::info!("Series Sync: No series to process");
        set_status(playlist.id, Status::Completed, &timezone).await?;
        // Advance the pipeline so the run is not left stuck in running
        return complete(sync_run_id).await;
    }

    // `RustWorker::fetchSeriesMetadata()`
    options.xtream = xtream_connection::connection(playlist.id).await?;
    if let Some(xtream) = &options.xtream {
        options.rate_limited = xtream_connection::is_rate_limited(xtream).await;
    }
    let total = options.total;
    FetchSeriesMetadata {
        options,
        timezone: timezone_name,
        context: json!({
            "sync_run_id": sync_run_id,
            "total": total,
            "notify": true,
            "overwrite_existing": false,
            "sync_stream_files": sync_stream_files,
            "started_at": app_time::instant().as_millisecond() as f64 / 1000.0,
        }),
    }
    .dispatch()
    .await?;

    // `notifySyncStarted()`
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        let chains = total.div_ceil(BATCH_SIZE).div_ceil(JOBS_PER_CHAIN);
        Notification::info()
            .title("Series Sync Started")
            .body(format!(
                "Processing {total} series in {chains} chain(s) of {JOBS_PER_CHAIN} jobs each..."
            ))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `SeriesMetadataFetched::handle()` for a sync run's fetch (`outcome` is the run's error when
/// it failed): the provider's outcome, then the phase completes as `CheckSeriesImportProgress`
/// does, or fails as the batch's `failed()` does.
pub async fn fetched(
    playlist_id: i64,
    sync_run_id: i64,
    context: &Value,
    outcome: Result<&Outcome, &str>,
) -> laravel::Result<()> {
    let playlist = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?;
    let timezone = GeneralSettings::load().await?.timezone();
    if playlist.is_some()
        && let Ok(outcome) = outcome
    {
        let xtream = xtream_connection::connection(playlist_id).await?;
        crate::media::on_demand::record_provider_outcome(
            playlist_id,
            xtream.as_ref(),
            outcome.promoted_url.as_deref(),
            outcome.cooldown_started,
            &timezone,
        )
        .await?;
    }

    let failure = match outcome {
        Err(message) => Some(message.to_owned()),
        Ok(outcome) if outcome.rate_limited => {
            // `XtreamRateLimitedException`'s message, retrying in fifteen minutes
            let retry_at = app_time::instant() + laravel::time::ToSpan::minutes(15);
            Some(format!(
                "Xtream account rate limited. Next attempt allowed at {}.",
                retry_at
                    .to_zoned_datetime(timezone.clone())
                    .strftime("%Y-%m-%dT%H:%M:%S%:z")
            ))
        }
        Ok(Outcome {
            failed_series: Some(series),
            ..
        }) => Some(format!(
            "Series metadata fetch failed for series {} ({}) on playlist {playlist_id}. Aborting sync run {sync_run_id}.",
            series.id, series.name
        )),
        Ok(_) => None,
    };
    match failure {
        Some(message) => failed(playlist_id, sync_run_id, &message, &timezone).await,
        None => progressed(playlist.as_ref(), sync_run_id, context, &timezone).await,
    }
}

/// `CheckSeriesImportProgress::handle()` for a sync run: the phase completes, the user hears
/// how long it took, and the playlist's series status completes.
async fn progressed(
    playlist: Option<&Playlist>,
    sync_run_id: i64,
    context: &Value,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let total = context.get("total").map_or(0, php::int);
    tracing::info!(total_series = total, "Series Import: All metadata batches complete");
    tracing::info!("Series Import: Handing off to SyncPipeline. run={sync_run_id}");
    complete(sync_run_id).await?;

    if context.get("notify").is_some_and(php::truthy)
        && let Some(user_id) = notifications::existing_user(playlist.and_then(|playlist| playlist.user_id)).await?
    {
        let started_at = context.get("started_at").and_then(Value::as_f64).unwrap_or(0.0);
        let now = app_time::instant().as_millisecond() as f64 / 1000.0;
        Notification::success()
            .title("Series Metadata Sync Complete")
            .body(format!(
                "Successfully processed {total} series in {}.",
                duration_text(now - started_at)
            ))
            .send_to(user_id)
            .await?;
    }

    if let Some(playlist) = playlist {
        set_status(playlist.id, Status::Completed, timezone).await?;
    }
    Ok(())
}

/// The completion toast's duration: whole minutes and seconds, or whole seconds under a minute
/// (PHP's `%` truncates the seconds before they're rounded).
fn duration_text(elapsed: f64) -> String {
    let duration = (elapsed * 100.0).round() / 100.0;
    let minutes = (duration / 60.0).floor();
    let seconds = (duration as i64) % 60;
    if minutes > 0.0 {
        format!("{minutes} minute(s) and {seconds} second(s)")
    } else {
        format!("{seconds} second(s)")
    }
}

/// `ProcessM3uImportSeriesEpisodes::failed()` for a sync run: the playlist's series status
/// fails with the error, and so does the run.
async fn failed(playlist_id: i64, sync_run_id: i64, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    tracing::error!(
        playlist_id,
        sync_run_id,
        error = message,
        "ProcessM3uImportSeriesEpisodes failed"
    );
    // `Str::limit($message, 255)`
    let limited = strings::str_limit(message, 255);
    let error = if limited.len() < message.len() {
        format!("{limited}...")
    } else {
        limited
    };
    set_status(playlist_id, Status::Failed(error), timezone).await?;
    if let Some(run) = SyncRun::query().filter(SyncRun::id.eq(sync_run_id)).first().await? {
        sync_pipeline::fail(run, &format!("Series metadata batch failed: {message}")).await?;
    }
    Ok(())
}

/// `completePhase($syncRunId, SyncRunPhase::SeriesMetadata)`, queued.
async fn complete(sync_run_id: i64) -> laravel::Result<()> {
    CompleteSyncPhase {
        sync_run_id,
        phase: SyncRunPhase::SeriesMetadata,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// The playlist's `preserve_series_metadata` and `auto_sync_series_stream_files`.
async fn series_columns(playlist_id: i64) -> laravel::Result<(bool, bool)> {
    let (preserve, sync_stream_files) = laravel::db::table("playlists")
        .select(["preserve_series_metadata", "auto_sync_series_stream_files"])
        .filter(laravel::db::col("id").eq(playlist_id))
        .first::<(Option<bool>, Option<bool>)>()
        .await?
        .unwrap_or_default();
    Ok((preserve.unwrap_or(false), sync_stream_files.unwrap_or(false)))
}

/// The series status a step leaves on the playlist.
enum Status {
    /// `processing`, its errors cleared and `series_progress` at 0.
    Processing,
    /// `completed` with `series_progress` at 100.
    Completed,
    /// `failed` with the error (`series_progress` left alone).
    Failed(String),
}

/// `$playlist->update([...])` of the series status, with `processing.series_processing` on
/// only while processing, touching `updated_at` only when a column changed.
async fn set_status(playlist_id: i64, status: Status, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    // `[...$playlist->processing ?? [], 'series_processing' => ...]`
    let mut processing = match playlist.processing.clone() {
        Some(Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    let series_processing = matches!(status, Status::Processing);
    let processing_changed = processing.get("series_processing") != Some(&Value::Bool(series_processing))
        || !matches!(playlist.processing, Some(Value::Object(_)));
    processing.insert("series_processing".into(), Value::Bool(series_processing));

    let (name, errors, progress) = match status {
        Status::Processing => ("processing", Some(None), Some(0.0)),
        Status::Completed => ("completed", None, Some(100.0)),
        Status::Failed(error) => ("failed", Some(Some(error)), None),
    };
    let mut values = Values::new();
    let mut dirty = false;
    if processing_changed {
        values = values.set("processing", Value::Object(processing));
        dirty = true;
    }
    if playlist.status != name {
        values = values.set("status", name);
        dirty = true;
    }
    if let Some(errors) = errors
        && playlist.errors != errors
    {
        values = values.set("errors", errors);
        dirty = true;
    }
    if let Some(progress) = progress
        && playlist.series_progress != progress
    {
        values = values.set("series_progress", progress);
        dirty = true;
    }
    if dirty {
        Playlist::query()
            .filter(Playlist::id.eq(playlist_id))
            .update_values(values.set("updated_at", app_time::to_second(app_time::now(timezone))))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_durations_like_check_series_import_progress() {
        assert_eq!(duration_text(4.56), "4 second(s)");
        assert_eq!(duration_text(59.999), "1 minute(s) and 0 second(s)");
        assert_eq!(duration_text(125.4), "2 minute(s) and 5 second(s)");
    }
}
