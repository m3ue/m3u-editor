//! `FetchTmdbIds::handle()`: the sync pipeline's VOD and Series TMDB phases (`start()`) and the
//! editor's lookups of any other scope (`start_scope()`) start the worker's lookup, and
//! `finished()` ends any lookup the worker ran (the completion notification, the genre
//! reclassify, then the phase, the post-completion jobs or the rest of the editor's chain).

use laravel::db::Condition;
use laravel::time::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::CompleteSyncPhase;
use crate::jobs::fetch_tmdb_ids::FetchTmdbIds;
use crate::media::on_demand;
use crate::media::tmdb::client::Config;
use crate::media::tmdb::genre_reclassify;
use crate::media::tmdb::ids::{Counts, Options};
use crate::media::tmdb::scope::Scope;
use crate::models::{Channel, Playlist, Series, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, callbacks};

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
    let lookup_scope_name = settings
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
            .filter(lookup_scope(
                &lookup_scope_name,
                Channel::enabled.eq(true),
                Channel::new.eq(true),
            ))
            .count()
            .await?
    } else {
        Series::query()
            .filter(Series::playlist_id.eq(playlist.id))
            .when(user_id.is_some(), |query| {
                query.filter(Series::user_id.eq(user_id.unwrap_or_default()))
            })
            .filter(lookup_scope(
                &lookup_scope_name,
                Series::enabled.eq(true),
                Series::new.eq(true),
            ))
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
        })
    };

    if count == 0 {
        // Nothing to look up: the genre groups are still reclassified and the phase completed,
        // as the editor's own empty run does (an empty run sends no notification)
        let timezone = app_time::timezone(timezone_name.as_deref());
        return finished(
            playlist.id,
            Outcome::Completed(&Counts::default()),
            &context(false),
            Some(&tmdb),
            &timezone,
        )
        .await;
    }

    // A lookup the size the batch used to split up still says so when it starts and ends
    let (vod_count, series_count) = if vod { (count, 0) } else { (0, count) };
    let batched = vod_count + series_count > BATCH_CHUNK_SIZE || series_count > SERIES_BATCH_CHUNK_SIZE;
    FetchTmdbIds {
        options: Options {
            kind: if vod { "vod" } else { "series" }.into(),
            playlist_id: playlist.id,
            ..lookup_options(&settings, tmdb, user_id, lookup_scope_name, false, false)
        },
        timezone: timezone_name,
        context: context(batched),
    }
    .dispatch()
    .await?;

    if batched {
        notify_started(user_id, vod_count, series_count).await?;
    }
    Ok(())
}

/// `FetchTmdbIds::rustOptions()`: a lookup's settings, without its items (a playlist run or a
/// resolved scope sets those).
pub fn lookup_options(
    settings: &GeneralSettings,
    tmdb: Config,
    user_id: Option<i64>,
    lookup_scope: String,
    overwrite_existing: bool,
    backfill_enrichment: bool,
) -> Options {
    let patterns = |name: &str| crate::playlist::output::items(settings.value(name));
    Options {
        kind: String::new(),
        playlist_id: 0,
        channel_ids: None,
        series_ids: None,
        user_id,
        lookup_scope,
        overwrite_existing,
        backfill_enrichment,
        auto_create_groups: settings.bool("tmdb_auto_create_groups", false),
        vod_name_filter_enabled: settings.bool("vod_stream_file_sync_name_filter_enabled", false),
        vod_name_filter_patterns: patterns("vod_stream_file_sync_name_filter_patterns"),
        series_name_filter_enabled: settings.bool("stream_file_sync_name_filter_enabled", false),
        series_name_filter_patterns: patterns("stream_file_sync_name_filter_patterns"),
        tmdb,
        confidence_threshold: settings
            .value("tmdb_confidence_threshold")
            .map_or(70, crate::support::json::int),
    }
}

/// `FetchTmdbIds::handle()` for a lookup outside the sync pipeline (the editor checked TMDB is
/// configured and sent its settings): the scope's VOD channels and series, looked up by the
/// worker. An empty scope still reclassifies and continues, as the editor's own empty run did.
pub async fn start_scope(
    scope: &Scope,
    options: Options,
    timezone_name: Option<String>,
    mut context: Value,
) -> laravel::Result<()> {
    let resolved = scope.resolve(options).await?;
    let tmdb = resolved.options.tmdb.clone();
    let user_id = notifications::existing_user(resolved.options.user_id).await?;
    context["vod_playlist_ids"] = json!(resolved.vod_playlist_ids);
    context["series_playlist_ids"] = json!(resolved.series_playlist_ids);

    if resolved.vod_count + resolved.series_count == 0 {
        context["batched"] = json!(false);
        let timezone = app_time::timezone(timezone_name.as_deref());
        return finished(
            resolved.options.playlist_id,
            Outcome::Completed(&Counts::default()),
            &context,
            Some(&tmdb),
            &timezone,
        )
        .await;
    }

    // A lookup the size the batch used to split up still says so when it starts and ends
    let batched = resolved.vod_count + resolved.series_count > BATCH_CHUNK_SIZE
        || resolved.series_count > SERIES_BATCH_CHUNK_SIZE;
    context["batched"] = json!(batched);
    FetchTmdbIds {
        options: resolved.options,
        timezone: timezone_name,
        context,
    }
    .dispatch()
    .await?;

    if batched {
        notify_started(user_id, resolved.vod_count, resolved.series_count).await?;
    }
    Ok(())
}

/// The notification a lookup the size of a batch sends when it starts.
async fn notify_started(user_id: Option<i64>, vod_count: i64, series_count: i64) -> laravel::Result<()> {
    let Some(user_id) = user_id else {
        return Ok(());
    };
    let chunks = div_ceil(vod_count, BATCH_CHUNK_SIZE) + div_ceil(series_count, SERIES_BATCH_CHUNK_SIZE);
    Notification::info()
        .title("TMDB Metadata Fetch Started")
        .body(format!(
            "Large lookup split into {chunks} jobs and queued for processing. You will receive a notification when the batch is complete."
        ))
        .send_to(user_id)
        .await
}

/// How a lookup ended.
pub enum Outcome<'a> {
    Completed(&'a Counts),
    Failed(Option<&'a str>),
}

/// What `FetchTmdbIds` hands the lookup to finish it.
#[derive(Debug, Default, Deserialize)]
struct Context {
    #[serde(default)]
    sync_run_id: Option<i64>,
    #[serde(default)]
    completion_phase: Option<String>,
    #[serde(default)]
    batched: bool,
    #[serde(default)]
    send_completion_notification: bool,
    #[serde(default)]
    user_id: Option<i64>,
    #[serde(default)]
    vod_playlist_ids: Option<Vec<i64>>,
    #[serde(default)]
    series_playlist_ids: Option<Vec<i64>>,
    /// The steps after the lookup (its `postCompletionJobs`).
    #[serde(default)]
    then: Option<Vec<Value>>,
    /// The rest of the editor's chain the lookup was a step of (`RustWorker::takeChain()`).
    #[serde(default)]
    chain: Option<String>,
}

/// A lookup the worker ran for `FetchTmdbIds`, finished as its batch's `finally()` did: the
/// completion notification (a run the size of a batch always reports, a smaller one when
/// asked to) or the failure one, the touched playlists' genre reclassify, then the pipeline
/// phase, the post-completion jobs or the rest of the chain. A pipeline phase completes even when
/// the lookup failed, and a batch-sized run still runs what follows.
pub async fn finished(
    playlist_id: i64,
    outcome: Outcome<'_>,
    raw_context: &Value,
    tmdb: Option<&Config>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let context: Context = serde_json::from_value(raw_context.clone()).unwrap_or_default();
    let phase = context
        .completion_phase
        .as_deref()
        .filter(|phase| !phase.is_empty())
        .and_then(SyncRunPhase::from_value);
    let user_id = notifications::existing_user(context.user_id.filter(|id| *id != 0)).await?;
    let failed = matches!(outcome, Outcome::Failed(_));

    match outcome {
        Outcome::Failed(message) => {
            tracing::error!(playlist_id, error = ?message, "FetchTmdbIds: Rust worker lookup failed");
            if let Some(user_id) = user_id {
                Notification::danger()
                    .title("TMDB Metadata Fetch Failed")
                    .body(format!(
                        "An error occurred while fetching TMDB metadata: {}",
                        message.unwrap_or("unknown error")
                    ))
                    .send_to(user_id)
                    .await?;
            }
        }
        Outcome::Completed(counts) if context.batched || context.send_completion_notification => {
            notify_batch_completed(user_id, counts).await?;
        }
        Outcome::Completed(_) => {}
    }

    // A pipeline phase's run covers its one playlist
    let is_vod_phase = phase == Some(SyncRunPhase::VodTmdb);
    let vod_ids = context.vod_playlist_ids.unwrap_or_else(|| {
        if phase.is_some() && is_vod_phase {
            vec![playlist_id]
        } else {
            Vec::new()
        }
    });
    let series_ids = context.series_playlist_ids.unwrap_or_else(|| {
        if phase.is_some() && !is_vod_phase {
            vec![playlist_id]
        } else {
            Vec::new()
        }
    });
    genre_reclassify::for_playlist_ids(&vod_ids, &series_ids, tmdb, timezone).await?;

    match (context.sync_run_id.filter(|id| *id != 0), phase) {
        (Some(sync_run_id), Some(phase)) => {
            CompleteSyncPhase { sync_run_id, phase }.dispatch().await?;
        }
        // The steps after it (`Bus::chain($postCompletionJobs)`) and the rest of the editor's
        // chain run once the lookup ended (a batch's once it was queued)
        _ => {
            let continues = context.chain.is_some_and(|chain| !chain.is_empty())
                || context.then.is_some_and(|steps| !steps.is_empty());
            if continues && (!failed || context.batched) {
                callbacks::resume_chain(raw_context).await?;
            }
        }
    }
    Ok(())
}

/// `FetchTmdbIds::notifyBatchCompleted()`.
async fn notify_batch_completed(user_id: Option<i64>, counts: &Counts) -> laravel::Result<()> {
    let Some(user_id) = user_id else {
        return Ok(());
    };
    let total = counts.found + counts.not_found + counts.skipped + counts.errors;
    let notification = if counts.errors > 0 {
        Notification::warning()
    } else {
        Notification::success()
    };
    notification
        .title(format!("TMDB Metadata Fetch Complete ({total} processed)"))
        .body(format!(
            "Found: {} | Not found: {} | Skipped (already had IDs): {} | Errors: {}",
            counts.found, counts.not_found, counts.skipped, counts.errors
        ))
        .send_to(user_id)
        .await
}

/// `applyScopeFilter()`: new items, enabled or new ones, or (by default) enabled ones.
pub(crate) fn lookup_scope(lookup_scope: &str, enabled: Condition, new: Condition) -> Condition {
    match lookup_scope {
        "new" => new,
        "both" => enabled | new,
        _ => enabled,
    }
}

fn div_ceil(count: i64, size: i64) -> i64 {
    (count + size - 1) / size
}
