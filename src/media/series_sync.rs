//! Series metadata runs: `ProcessM3uImportSeries` and `ProcessM3uImportSeriesEpisodes` start
//! them (a playlist's eligible series, every playlist of a user's, or named series, for
//! `playlist.fetch-series-metadata`), and `SeriesMetadataFetched` with
//! `CheckSeriesImportProgress` (or the batch's `failed()`) finish them: the sync pipeline's
//! Series Metadata phase, or the TMDB lookup and STRM sync that follow outside it.

use laravel::db::Values;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::jobs::{CompleteSyncPhase, FetchSeriesMetadata};
use crate::media::series_metadata::{self, Options, Outcome};
use crate::media::tmdb::scope::Scope;
use crate::models::{Episode, Playlist, Series, SyncRun, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::playlist::follow_ups::{self, FollowUp, StrmScope, TmdbLookup};
use crate::playlist::{sync_pipeline, xtream_connection};
use crate::support::lang;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php, strings};

/// `ProcessM3uImportSeriesEpisodes::BATCH_SIZE`.
const BATCH_SIZE: usize = 100;
/// `CheckSeriesImportProgress::JOBS_PER_CHAIN`.
const JOBS_PER_CHAIN: usize = 10;

/// What a series metadata run was asked for: `ProcessM3uImportSeriesEpisodes`' arguments.
#[derive(Debug, Clone)]
pub struct Request {
    /// Whose series are fetched, and who hears about it.
    pub user_id: Option<i64>,
    pub notify: bool,
    pub overwrite_existing: bool,
    pub sync_stream_files: Option<bool>,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            user_id: None,
            notify: true,
            overwrite_existing: false,
            sync_stream_files: Some(true),
        }
    }
}

/// `ProcessM3uImportSeries(force: true)` for a sync run, then its bulk
/// `ProcessM3uImportSeriesEpisodes::fetchPlaylist()`: the playlist's eligible series, fetched by
/// the worker; with none, the phase finishes straight away.
pub async fn start(playlist: &Playlist, sync_run_id: i64, timezone_name: Option<String>) -> laravel::Result<()> {
    process_playlist(playlist, Some(sync_run_id), false, timezone_name).await
}

/// `ProcessM3uImportSeries(force: true)`: the playlist's series status starts processing, then
/// its eligible series are fetched, their STRM files synced as the playlist says.
pub async fn process_playlist(
    playlist: &Playlist,
    sync_run_id: Option<i64>,
    overwrite_existing: bool,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    set_status(playlist.id, Status::Processing, &timezone).await?;
    let (_, sync_stream_files) = series_columns(playlist.id).await?;
    let request = Request {
        user_id: playlist.user_id,
        notify: true,
        overwrite_existing,
        sync_stream_files: Some(sync_stream_files),
    };
    fetch_playlist(playlist, sync_run_id, &request, timezone_name).await
}

/// `ProcessM3uImportSeriesEpisodes::handle()` for every playlist of the user's with series to
/// fetch, one run each.
pub async fn process_all(request: &Request, timezone_name: Option<String>) -> laravel::Result<()> {
    let Some(user_id) = request.user_id else {
        return Ok(());
    };
    let playlists = Playlist::query()
        .filter(Playlist::user_id.eq(user_id))
        .order_by(Playlist::id.asc())
        .get()
        .await?;
    for playlist in playlists {
        let eligible = series_metadata::eligible_series(&Options {
            playlist_id: playlist.id,
            user_id: request.user_id,
            overwrite_existing: request.overwrite_existing,
            ..Options::default()
        })
        .exists()
        .await?;
        if eligible {
            fetch_playlist(&playlist, None, request, timezone_name.clone()).await?;
        }
    }
    Ok(())
}

/// `fetchNamedSeries()`: one run per playlist of the named series (each has its own
/// provider), fetched eligible or not, without the playlist's progress.
pub async fn process_named(
    series_ids: &[i64],
    request: &Request,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let series = Series::query()
        .filter(Series::id.is_in(series_ids.to_vec()) & Series::playlist_id.is_not_null())
        .order_by(Series::id.asc())
        .get()
        .await?;
    let mut by_playlist: Vec<(i64, Vec<i64>)> = Vec::new();
    for series in series {
        let playlist_id = series.playlist_id.unwrap_or_default();
        match by_playlist.iter_mut().find(|(id, _)| *id == playlist_id) {
            Some((_, ids)) => ids.push(series.id),
            None => by_playlist.push((playlist_id, vec![series.id])),
        }
    }
    for (playlist_id, ids) in by_playlist {
        let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
            continue;
        };
        // `RustWorker::fetchSeriesMetadataItems()`
        let (preserve_series_metadata, _) = series_columns(playlist.id).await?;
        let mut options = Options {
            playlist_id: playlist.id,
            user_id: playlist.user_id,
            total: ids.len(),
            preserve_series_metadata: !request.overwrite_existing && preserve_series_metadata,
            overwrite_existing: request.overwrite_existing,
            abort_on_failure: false,
            throttle: xtream_connection::provider_throttle(&settings),
            series_ids: Some(ids.clone()),
            ..Options::default()
        };
        options.xtream = xtream_connection::connection(playlist.id).await?;
        if let Some(xtream) = &options.xtream {
            options.rate_limited = xtream_connection::is_rate_limited(xtream).await;
        }
        FetchSeriesMetadata {
            options,
            timezone: timezone_name.clone(),
            context: json!({
                "sync_run_id": null,
                "items": true,
                "series_ids": ids,
                "notify": request.notify,
                "overwrite_existing": request.overwrite_existing,
                "sync_stream_files": request.sync_stream_files.unwrap_or(false),
            }),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `ProcessM3uImportSeriesEpisodes::fetchPlaylist()`: the playlist's eligible series, finished
/// by [`fetched`]; with none, the playlist's series status completes (and a sync run's phase).
pub async fn fetch_playlist(
    playlist: &Playlist,
    sync_run_id: Option<i64>,
    request: &Request,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let (preserve_series_metadata, _) = series_columns(playlist.id).await?;
    let mut options = Options {
        playlist_id: playlist.id,
        user_id: request.user_id,
        total: 0,
        xtream: None,
        rate_limited: false,
        preserve_series_metadata: !request.overwrite_existing && preserve_series_metadata,
        overwrite_existing: request.overwrite_existing,
        // A pipeline sync run aborts on the first series it could not fetch
        abort_on_failure: sync_run_id.is_some(),
        throttle: xtream_connection::provider_throttle(&settings),
        series_ids: None,
        // `fetchMetadata(refresh: $this->overwrite_existing)`: an overwrite also takes the
        // provider's plot, cover and other columns, not just the metadata (#1938)
        refresh: request.overwrite_existing,
        prefer_tmdb: false,
    };
    options.total = series_metadata::eligible_series(&options).count().await? as usize;
    if options.total == 0 {
        tracing::info!("Series Sync: No series to process");
        set_status(playlist.id, Status::Completed, &timezone).await?;
        // Advance the pipeline so the run is not left stuck in running
        if let Some(sync_run_id) = sync_run_id {
            complete(sync_run_id).await?;
        }
        return Ok(());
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
            "notify": request.notify,
            "overwrite_existing": request.overwrite_existing,
            "sync_stream_files": request.sync_stream_files,
            "started_at": app_time::instant().as_millisecond() as f64 / 1000.0,
        }),
    }
    .dispatch()
    .await?;

    // `notifySyncStarted()`
    if let Some(user_id) = notifications::existing_user(request.user_id).await? {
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

/// `SeriesMetadataFetched::handle()` (`outcome` is the run's error when it failed): the
/// provider's outcome, then the run finishes as `CheckSeriesImportProgress` does, or fails as
/// the batch's `failed()` does. Named series finish as `Series::fetchMetadata()` does.
pub async fn fetched(playlist_id: i64, context: &Value, outcome: Result<&Outcome, &str>) -> laravel::Result<()> {
    let sync_run_id = context.get("sync_run_id").filter(|id| php::truthy(id)).map(php::int);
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

    if context.get("items").is_some_and(php::truthy) {
        if let (Some(playlist), Ok(outcome)) = (&playlist, outcome) {
            finish_items(playlist, context, outcome).await?;
        }
        return Ok(());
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
            "Series metadata fetch failed for series {} ({}) on playlist {playlist_id}. Aborting sync run {}.",
            series.id,
            series.name,
            sync_run_id.map(|id| id.to_string()).unwrap_or_default()
        )),
        Ok(_) => None,
    };
    match failure {
        Some(message) => failed(playlist_id, sync_run_id, &message, &timezone).await,
        None => {
            let failed = outcome.map_or(0, |outcome| outcome.failed);
            progressed(playlist.as_ref(), sync_run_id, context, failed, &timezone).await
        }
    }
}

/// `CheckSeriesImportProgress::handle()`: a sync run's phase completes, or the playlist's TMDB
/// lookup and STRM sync follow; the user hears how long it took, and how many of the series
/// (`failed`) the provider couldn't give, and the playlist's series status completes.
async fn progressed(
    playlist: Option<&Playlist>,
    sync_run_id: Option<i64>,
    context: &Value,
    failed: usize,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let total = context.get("total").map_or(0, php::int);
    let playlist_id = playlist.map(|playlist| playlist.id);
    let user_id = playlist.and_then(|playlist| playlist.user_id);
    tracing::info!(total_series = total, "Series Import: All metadata batches complete");
    match sync_run_id {
        Some(sync_run_id) => {
            tracing::info!("Series Import: Handing off to SyncPipeline. run={sync_run_id}");
            complete(sync_run_id).await?;
        }
        None => {
            let strm = context.get("sync_stream_files").is_some_and(php::truthy).then(|| {
                FollowUp::SeriesStrm(StrmScope {
                    playlist_id,
                    user_id,
                    notify: true,
                    ..StrmScope::default()
                })
            });
            let steps = if GeneralSettings::load().await?.bool("tmdb_auto_lookup_on_import", false) {
                tracing::info!("Series Import: Queuing bulk TMDB fetch for playlist");
                std::iter::once(FollowUp::TmdbLookup(TmdbLookup {
                    scope: Scope {
                        series_playlist_id: playlist_id,
                        ..Scope::default()
                    },
                    overwrite_existing: context.get("overwrite_existing").is_some_and(php::truthy),
                    user_id,
                    send_completion_notification: false,
                    ..TmdbLookup::default()
                }))
                .chain(strm)
                .collect()
            } else {
                if strm.is_some() {
                    tracing::info!("Series Import: Queuing STRM sync");
                }
                strm.into_iter().collect()
            };
            follow_ups::run(steps).await?;
        }
    }

    if context.get("notify").is_some_and(php::truthy)
        && let Some(user_id) = notifications::existing_user(user_id).await?
    {
        let started_at = context.get("started_at").and_then(Value::as_f64).unwrap_or(0.0);
        let now = app_time::instant().as_millisecond() as f64 / 1000.0;
        let notification = if failed > 0 && failed as i64 >= total {
            Notification::danger().title("Series Metadata Sync Complete").body(lang::trans(
                "All :count series metadata fetch(es) failed. Previously fetched metadata was kept; nothing new was retrieved.",
                &[("count", &failed)],
            ))
        } else if failed > 0 {
            Notification::warning().title("Series Metadata Sync Complete").body(lang::trans(
                ":failed of :total series metadata fetch(es) failed. Successful series were kept; failed ones will be retried on the next sync.",
                &[("failed", &failed), ("total", &total)],
            ))
        } else {
            Notification::success()
                .title("Series Metadata Sync Complete")
                .body(format!(
                    "Successfully processed {total} series in {}.",
                    duration_text(now - started_at)
                ))
        };
        notification.send_to(user_id).await?;
    }

    if let Some(playlist) = playlist {
        set_status(playlist.id, Status::Completed, timezone).await?;
    }
    Ok(())
}

/// `SeriesMetadataFetched::finishItems()`: the fetched series' TMDB lookup and STRM sync, then
/// the "Series Sync Completed" toast (a single series counts its episodes).
async fn finish_items(playlist: &Playlist, context: &Value, outcome: &Outcome) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let overwrite_existing = context.get("overwrite_existing").is_some_and(php::truthy);
    let fetched = Series::query()
        .filter(Series::id.is_in(outcome.fetched_ids.clone().unwrap_or_default()) & Series::enabled.eq(true))
        .order_by(Series::id.asc())
        .pluck(Series::id)
        .await?;
    if !fetched.is_empty() {
        let mut steps = Vec::new();
        if settings.bool("tmdb_auto_lookup_on_import", false) {
            steps.push(FollowUp::TmdbLookup(TmdbLookup {
                scope: Scope {
                    series_ids: Some(fetched.iter().map(|id| json!(id)).collect()),
                    ..Scope::default()
                },
                overwrite_existing,
                send_completion_notification: false,
                ..TmdbLookup::default()
            }));
        }
        if context.get("sync_stream_files").is_some_and(php::truthy) {
            steps.push(FollowUp::SeriesStrm(StrmScope {
                ids: Some(fetched),
                notify: false,
                ..StrmScope::default()
            }));
        }
        follow_ups::run(steps).await?;
    }

    let succeeded = outcome.succeeded_ids.clone().unwrap_or_default();
    let Some(user_id) = notifications::existing_user(playlist.user_id).await? else {
        return Ok(());
    };
    if !context.get("notify").is_some_and(php::truthy) || succeeded.is_empty() {
        return Ok(());
    }
    let strm_note = if settings.bool("stream_file_sync_enabled", false) {
        " .strm file sync is enabled, syncing now."
    } else {
        " .strm file sync is not enabled."
    };
    let named = context.get("series_ids").and_then(Value::as_array).map_or(0, Vec::len);
    let single = if named == 1 {
        Series::query().filter(Series::id.eq(succeeded[0])).first().await?
    } else {
        None
    };
    let body = match single {
        Some(series) => {
            let episodes = Episode::query()
                .filter(Episode::series_id.eq(series.id))
                .count()
                .await?;
            format!(
                "Series sync completed successfully for \"{}\". Imported {episodes} episodes.{strm_note}",
                series.name.unwrap_or_default()
            )
        }
        None => format!(
            "{}{strm_note}",
            lang::trans(
                "Series sync completed successfully for :count series.",
                &[("count", &succeeded.len())]
            )
        ),
    };
    Notification::success()
        .title("Series Sync Completed")
        .body(body)
        .send_to(user_id)
        .await?;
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

/// `ProcessM3uImportSeriesEpisodes::failed()`: the playlist's series status fails with the
/// error, and so does a sync run.
async fn failed(playlist_id: i64, sync_run_id: Option<i64>, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    tracing::error!(
        playlist_id,
        ?sync_run_id,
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
    if let Some(sync_run_id) = sync_run_id
        && let Some(run) = SyncRun::query().filter(SyncRun::id.eq(sync_run_id)).first().await?
    {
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
