//! The sync pipeline's VOD and Series TMDB phases: `FetchTmdbIds::handle()` for one playlist's
//! VOD channels or series starts the worker's lookup. The editor's `TmdbIdsFetched` still
//! finishes it (its genre reclassify is PHP's), and the worker hands it an empty run's outcome
//! when there's nothing to look up.

use laravel::db::Condition;
use serde_json::json;

use crate::jobs::CompleteSyncPhase;
use crate::jobs::fetch_tmdb_ids::FetchTmdbIds;
use crate::media::on_demand;
use crate::media::tmdb::ids::Options;
use crate::models::{Channel, Playlist, Series, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::support::callbacks;
use crate::support::settings::GeneralSettings;

/// `FetchTmdbIds::BATCH_CHUNK_SIZE`.
const BATCH_CHUNK_SIZE: i64 = 100;
/// `FetchTmdbIds::SERIES_BATCH_CHUNK_SIZE`.
const SERIES_BATCH_CHUNK_SIZE: i64 = 50;

/// `FetchTmdbIds::dispatch(vodPlaylistId: / seriesPlaylistId:, lookupScope:, user:,
/// sendCompletionNotification: false, syncRunId:, completionPhase:)` for the run's phase,
/// handled: the playlist's channels or series in the lookup scope, looked up by the worker.
pub async fn start(
    playlist: &Playlist,
    sync_run_id: i64,
    phase: SyncRunPhase,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let vod = phase == SyncRunPhase::VodTmdb;
    // `$playlist->user`
    let user_id = notifications::existing_user(playlist.user_id).await?;
    let lookup_scope = settings
        .string("tmdb_auto_lookup_all_new")
        .unwrap_or_else(|| "enabled".into());
    tracing::info!(playlist_id = playlist.id, vod, ?user_id, "FetchTmdbIds: Starting job");

    let Some(tmdb) = on_demand::tmdb_config(&settings) else {
        tracing::warn!("FetchTmdbIds: TMDB API key not configured");
        if let Some(user_id) = user_id {
            Notification::danger()
                .title("TMDB Metadata Fetch Failed")
                .body("TMDB API key is not configured. Please add your API key in Settings.")
                .send_to(user_id)
                .await?;
        }
        // Still advance the pipeline so the phases after it run
        CompleteSyncPhase { sync_run_id, phase }.dispatch().await?;
        return Ok(());
    };

    let count = if vod {
        Channel::query()
            .filter(Channel::is_vod.eq(true) & Channel::playlist_id.eq(playlist.id))
            .when(user_id.is_some(), |query| {
                query.filter(Channel::user_id.eq(user_id.unwrap_or_default()))
            })
            .filter(scope(&lookup_scope, Channel::enabled.eq(true), Channel::new.eq(true)))
            .count()
            .await?
    } else {
        Series::query()
            .filter(Series::playlist_id.eq(playlist.id))
            .when(user_id.is_some(), |query| {
                query.filter(Series::user_id.eq(user_id.unwrap_or_default()))
            })
            .filter(scope(&lookup_scope, Series::enabled.eq(true), Series::new.eq(true)))
            .count()
            .await?
    } as i64;
    let playlist_ids = |kind: bool| if kind { json!([playlist.id]) } else { json!([]) };
    let context = |batched: bool| {
        json!({
            "sync_run_id": sync_run_id,
            "completion_phase": phase.value(),
            "batched": batched,
            "send_completion_notification": false,
            "user_id": user_id,
            "vod_playlist_ids": playlist_ids(vod),
            "series_playlist_ids": playlist_ids(!vod),
            "post_completion": null,
        })
    };

    if count == 0 {
        // Nothing to look up: the editor reclassifies the genre groups and completes the
        // phase, as its own empty run does (an empty run sends no notification)
        callbacks::push(
            "import",
            "App\\Jobs\\RustWorker\\TmdbIdsFetched@handle",
            json!({
                "playlist_id": playlist.id,
                "stage": "completed",
                "result": {"found": 0, "not_found": 0, "skipped": 0, "errors": 0},
                "context": context(false),
            }),
        )
        .await?;
        return Ok(());
    }

    // A lookup the size the batch used to split up still says so when it starts and ends
    let (vod_count, series_count) = if vod { (count, 0) } else { (0, count) };
    let batched = vod_count + series_count > BATCH_CHUNK_SIZE || series_count > SERIES_BATCH_CHUNK_SIZE;
    let patterns = |name: &str| crate::playlist::output::items(settings.value(name));
    FetchTmdbIds {
        options: Options {
            kind: if vod { "vod" } else { "series" }.into(),
            playlist_id: playlist.id,
            channel_ids: None,
            series_ids: None,
            user_id,
            lookup_scope,
            overwrite_existing: false,
            backfill_enrichment: false,
            auto_create_groups: settings.bool("tmdb_auto_create_groups", false),
            vod_name_filter_enabled: settings.bool("vod_stream_file_sync_name_filter_enabled", false),
            vod_name_filter_patterns: patterns("vod_stream_file_sync_name_filter_patterns"),
            series_name_filter_enabled: settings.bool("stream_file_sync_name_filter_enabled", false),
            series_name_filter_patterns: patterns("stream_file_sync_name_filter_patterns"),
            tmdb,
            confidence_threshold: settings
                .value("tmdb_confidence_threshold")
                .map_or(70, crate::support::json::int),
        },
        timezone: timezone_name,
        context: context(batched),
    }
    .dispatch()
    .await?;

    if batched && let Some(user_id) = user_id {
        let chunks = div_ceil(vod_count, BATCH_CHUNK_SIZE) + div_ceil(series_count, SERIES_BATCH_CHUNK_SIZE);
        Notification::info()
            .title("TMDB Metadata Fetch Started")
            .body(format!(
                "Large lookup split into {chunks} jobs and queued for processing. You will receive a notification when the batch is complete."
            ))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `applyScopeFilter()`: new items, enabled or new ones, or (by default) enabled ones.
fn scope(lookup_scope: &str, enabled: Condition, new: Condition) -> Condition {
    match lookup_scope {
        "new" => new,
        "both" => enabled | new,
        _ => enabled,
    }
}

fn div_ceil(count: i64, size: i64) -> i64 {
    (count + size - 1) / size
}
