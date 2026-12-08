//! The sync pipeline's VOD Metadata phase: `ProcessVodChannels::fetchPlaylist()` starts it (the
//! playlist's due movies, in chunks, for `playlist.fetch-vod-metadata`), and
//! `VodMetadataFetched` with `ProcessVodChannelsComplete` finish it. Runs outside the pipeline
//! (the fetch actions, a manual fetch) still finish in the editor.

use laravel::db::Values;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::jobs::{CompleteSyncPhase, FetchVodMetadata};
use crate::media::on_demand;
use crate::media::vod_metadata::{Options, Outcome};
use crate::models::{Channel, Playlist, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::playlist::xtream_connection;
use crate::support::lang;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// `ProcessVodChannels::CHUNK_SIZE`.
const CHUNK_SIZE: usize = 100;

/// `ProcessVodChannels::fetchPlaylist()` for a sync run: the playlist's enabled movies without
/// metadata, fetched in chunks of 100; with none due, the phase finishes straight away.
pub async fn start(playlist: &Playlist, sync_run_id: i64, timezone_name: Option<String>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let ids = Channel::query()
        .filter(Channel::playlist_id.eq(playlist.id))
        .filter(Channel::is_vod.eq(true) & Channel::enabled.eq(true) & Channel::source_id.is_not_null())
        .filter(Channel::last_metadata_fetch.is_null())
        .order_by(Channel::id.asc())
        .pluck(Channel::id)
        .await?;

    if ids.is_empty() {
        tracing::info!("No VOD channels to process for playlist ID {}", playlist.id);
        set_status(playlist.id, "completed", None, 100.0, &timezone).await?;
        // Still finish the phase, so the TMDB and STRM phases run
        return finish(playlist.id, sync_run_id, 0, 0).await;
    }

    set_status(playlist.id, "processing", Some(None), 0.0, &timezone).await?;
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        Notification::info()
            .title("VOD Sync Started")
            .body(format!(
                "Processing {} VOD channels for playlist: {}. This may take a while.",
                ids.len(),
                playlist.name
            ))
            .send_to(user_id)
            .await?;
    }
    let chunks: Vec<Vec<i64>> = ids.chunks(CHUNK_SIZE).map(<[i64]>::to_vec).collect();
    tracing::info!(
        "Starting chunked VOD processing for playlist ID {}: {} channels in {} chunks",
        playlist.id,
        ids.len(),
        chunks.len()
    );

    // `RustWorker::fetchVodMetadata()`
    let xtream = xtream_connection::connection(playlist.id).await?;
    let rate_limited = match &xtream {
        Some(xtream) => xtream_connection::is_rate_limited(xtream).await,
        None => false,
    };
    FetchVodMetadata {
        options: Options {
            playlist_id: playlist.id,
            chunks,
            xtream,
            rate_limited,
            throttle: xtream_connection::provider_throttle(&settings),
            batch_concurrency: crate::config::editor().queue_max_processes(),
            items: false,
            refresh: false,
            prefer_tmdb: false,
        },
        timezone: timezone_name,
        context: json!({"sync_run_id": sync_run_id}),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `VodMetadataFetched::handle()` for a sync run's fetch (`outcome` is `None` when the run
/// failed): the release years, the provider's outcome and a warning about a stopped chunk,
/// then `ProcessVodChannelsComplete`.
pub async fn fetched(playlist_id: i64, sync_run_id: i64, outcome: Result<&Outcome, &str>) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    let timezone = GeneralSettings::load().await?.timezone();
    let (attempted, failed) = match outcome {
        Err(message) => {
            tracing::error!(playlist_id, error = message, "VOD metadata: Rust worker run failed");
            (0, 0)
        }
        Ok(outcome) => {
            on_demand::set_release_years(playlist_id, &outcome.release_dates, &timezone).await?;
            let xtream = xtream_connection::connection(playlist_id).await?;
            on_demand::record_provider_outcome(
                playlist_id,
                xtream.as_ref(),
                outcome.promoted_url.as_deref(),
                outcome.cooldown_started,
                &timezone,
            )
            .await?;
            warn_about_failed_chunks(&playlist, outcome.failed_chunks, outcome.total_chunks).await?;
            (outcome.attempted, outcome.failed)
        }
    };
    finish(playlist_id, sync_run_id, attempted, failed).await
}

/// `warnAboutFailedChunks()`: the chunk a rate limit stopped.
async fn warn_about_failed_chunks(playlist: &Playlist, failed: u64, total: usize) -> laravel::Result<()> {
    if failed == 0 {
        return Ok(());
    }
    let error = lang::trans(
        ":failed of :total VOD chunk(s) failed while processing \":playlist\". Successfully processed channels were kept; failed ones will be retried on the next sync.",
        &[("failed", &failed), ("total", &total), ("playlist", &playlist.name)],
    );
    tracing::warn!("{error}");
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        Notification::warning()
            .title(lang::trans(
                "VOD sync completed with errors on \":playlist\"",
                &[("playlist", &playlist.name)],
            ))
            .body(error)
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `ProcessVodChannelsComplete::handle()` for a sync run: the playlist's VOD status, the
/// outcome's notification, then the phase completes. A run whose every attempted fetch failed
/// keeps an error on the playlist.
pub async fn finish(playlist_id: i64, sync_run_id: i64, attempted: u64, failed: u64) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    let timezone = GeneralSettings::load().await?.timezone();
    let all_failed = attempted > 0 && failed >= attempted;
    let partially_failed = !all_failed && failed > 0;
    let error = all_failed.then(|| {
        format!(
            "VOD metadata sync completed, but all {attempted} attempted channel(s) failed to fetch metadata from the provider."
        )
    });
    set_status(playlist.id, "completed", Some(error), 100.0, &timezone).await?;
    tracing::info!("Completed processing VOD channels for playlist ID {}", playlist.id);

    let with_errors = || {
        lang::trans(
            "VOD sync completed with errors on \":playlist\"",
            &[("playlist", &playlist.name)],
        )
    };
    let notification = if all_failed {
        Notification::danger().title(with_errors()).body(lang::trans(
            "All :count attempted VOD metadata fetch(es) failed. Previously fetched metadata was kept; nothing new was retrieved.",
            &[("count", &attempted)],
        ))
    } else if partially_failed {
        Notification::warning().title(with_errors()).body(lang::trans(
            ":failed of :attempted VOD metadata fetch(es) failed. Successful channels were kept; failed ones will be retried on the next sync.",
            &[("failed", &failed), ("attempted", &attempted)],
        ))
    } else {
        Notification::success()
            .title(lang::get("VOD Sync Completed"))
            .body(lang::trans(
                "VOD sync completed successfully for playlist \":playlist\".",
                &[("playlist", &playlist.name)],
            ))
    };
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        notification.send_to(user_id).await?;
    }

    tracing::info!("VOD Complete: Handing off to SyncPipeline. run={sync_run_id}");
    CompleteSyncPhase {
        sync_run_id,
        phase: SyncRunPhase::VodMetadata,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `$playlist->update([...])` of the VOD status: `processing.vod_processing` (on while
/// processing), `status`, `errors` (when given) and `vod_progress`, touching `updated_at` only
/// when one changed.
async fn set_status(
    playlist_id: i64,
    status: &str,
    errors: Option<Option<String>>,
    vod_progress: f64,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    // Re-read: a fetch may have moved the progress since the caller loaded the playlist
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    // `[...$playlist->processing ?? [], 'vod_processing' => ...]`
    let mut processing = match playlist.processing.clone() {
        Some(Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    let vod_processing = status == "processing";
    let processing_changed = processing.get("vod_processing") != Some(&Value::Bool(vod_processing));
    processing.insert("vod_processing".into(), Value::Bool(vod_processing));

    let mut values = Values::new();
    let mut dirty = false;
    if processing_changed || !matches!(playlist.processing, Some(Value::Object(_))) {
        values = values.set("processing", Value::Object(processing));
        dirty = true;
    }
    if playlist.status != status {
        values = values.set("status", status);
        dirty = true;
    }
    if let Some(errors) = errors
        && playlist.errors != errors
    {
        values = values.set("errors", errors);
        dirty = true;
    }
    if playlist.vod_progress != vod_progress {
        values = values.set("vod_progress", vod_progress);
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

/// The sync run a fetch's context names (`context['sync_run_id']`), unless it's the fetch
/// actions' named channels.
pub fn pipeline_run(context: &Value) -> Option<i64> {
    if context.get("items").is_some_and(php::truthy) {
        return None;
    }
    context.get("sync_run_id").filter(|id| php::truthy(id)).map(php::int)
}
