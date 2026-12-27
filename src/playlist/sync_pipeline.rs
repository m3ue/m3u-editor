//! The editor's `SyncPipelineService`: a playlist import's sync run (`startImport()`,
//! `startRun()`), and its progression from phase to phase (`completePhase()`,
//! `dispatchPhase()`, `finish()`, `fail()`). Every phase's jobs are built and queued here.

use laravel::db::{self, Values, col};
use laravel::model::update;
use laravel::time::{Timestamp, ToSpan};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::jobs::{
    CompleteSyncPhase, MatchPlaylistMediaSources, MergePlaylistChannels, MergePlaylistSeries, ProbeLiveStreams,
    ProbeVodStreams, RunChannelEnableRules, RunFindReplaceRules, SyncSeriesStrm, SyncVodStrm,
};
use crate::models::{ChannelScrubber, Playlist, StreamFileSetting, SyncRun, SyncRunPhase as Phase};
use crate::playlist::channel_merge::AutoMerge;
use crate::playlist::stream_probe::{LiveOptions, VodOptions};
use crate::playlist::strm_sync::{self, SeriesOptions};
use crate::support::app_time;
use crate::support::php_cache::CacheLock;
use crate::support::settings::GeneralSettings;
use crate::xtream::{get_base_url, login::internal_auth_password};

/// A playlist as `startImport()` reads it.
pub struct Started<'a> {
    pub playlist_id: i64,
    pub user_id: Option<i64>,
    /// `$playlist->updated_at`, as the editor stored it (its wall clock).
    pub updated_at: Option<Timestamp>,
    pub trigger: &'a str,
}

/// `SyncPipelineService::startImport()`: the playlist's running sync run, unless it went
/// quiet after its import (then it's failed and replaced), else a new one at the Import
/// phase. Under the editor's `sync_pipeline_start:{id}` cache lock; `now` is the app
/// timezone's wall clock, to the second.
pub async fn start_import(playlist: &Started<'_>, now: Timestamp) -> laravel::Result<i64> {
    let name = format!("sync_pipeline_start:{}", playlist.playlist_id);
    // `Cache::lock($key, 10)->block(5, ...)`: a lock still held after 5 seconds throws
    let Some(lock) = CacheLock::block(&name, 10, 5).await else {
        return Err(laravel::Error::msg(format!(
            "Unable to acquire lock [{name}] within 5 seconds"
        )));
    };
    let started = start_locked(playlist, now).await;
    lock.release().await;
    started
}

async fn start_locked(playlist: &Started<'_>, now: Timestamp) -> laravel::Result<i64> {
    let existing = db::table("sync_runs")
        .select(["id", "updated_at", "phase_statuses"])
        .filter(col("playlist_id").eq(playlist.playlist_id))
        .filter(col("status").eq("running"))
        .order_by(col("started_at").desc())
        .first::<(i64, Option<Timestamp>, Value)>()
        .await?;

    if let Some((id, updated_at, phase_statuses)) = existing {
        let stale_minutes = crate::config::editor().sync_run_stale_minutes();
        // `$existing->updated_at?->max($playlist->updated_at) ?? $playlist->updated_at`
        // (Carbon's `max(null)` compares with now)
        let heartbeat = match updated_at {
            Some(run) => Some(run.max(playlist.updated_at.unwrap_or(now))),
            None => playlist.updated_at,
        };
        let cutoff = now - stale_minutes.minutes();
        let stale = import_complete(&phase_statuses) && heartbeat.is_none_or(|heartbeat| heartbeat < cutoff);
        if !stale {
            tracing::info!(
                run = id,
                playlist = playlist.playlist_id,
                trigger = playlist.trigger,
                "SyncPipeline: startImport skipped, a run is already active"
            );
            return Ok(id);
        }
        db::table("sync_runs")
            .filter(col("id").eq(id))
            .update(
                Values::new()
                    .set("status", "failed")
                    .set("finished_at", now)
                    .set("updated_at", now),
            )
            .await?;
        tracing::info!(
            stale_run = id,
            playlist = playlist.playlist_id,
            trigger = playlist.trigger,
            "SyncPipeline: startImport failed a stale run (import complete, no heartbeat for {stale_minutes}+ minutes)"
        );
    }

    db::table("sync_runs")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist.playlist_id)
                .set("user_id", playlist.user_id)
                .set("trigger", playlist.trigger)
                .set("status", "running")
                .set("current_phase", "import")
                .set("phases", json!(["import"]))
                .set("phase_statuses", json!({}))
                .set(
                    "context",
                    json!({ "playlist_id": playlist.playlist_id, "user_id": playlist.user_id }),
                )
                .set("started_at", now)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await
}

/// Claims a run's import: false when another job is already importing for the run, or has
/// (requests during a sync share its run). The run's row is locked, so one of two jobs starting
/// together gets it. A run that ended isn't guarded.
pub async fn claim_import(run_id: i64) -> laravel::Result<bool> {
    let at = app_time::iso8601(&GeneralSettings::load().await?.timezone());
    let now = timestamp().await?;
    db::transaction(async |_| {
        let run = SyncRun::query()
            .filter(SyncRun::id.eq(run_id))
            .lock_for_update()
            .first()
            .await?;
        let Some(mut run) = run.filter(SyncRun::is_running) else {
            return Ok(true);
        };
        if run.is_phase_complete(Phase::Import) || run.status_for_phase(Phase::Import) == "running" {
            return Ok(false);
        }
        run.mark_phase(Phase::Import, "running", &at);
        write_phases(&run, now).await?;
        Ok(true)
    })
    .await
}

/// `SyncPipelineService::startRun()`: a built run marked running at its first pending phase,
/// which is dispatched; a run with nothing pending finishes.
pub async fn start_run(run_id: i64) -> laravel::Result<()> {
    let Some(mut run) = SyncRun::query().filter(SyncRun::id.eq(run_id)).first().await? else {
        return Ok(());
    };
    let Some(first) = run.next_pending_phase() else {
        return finish(run).await;
    };
    let now = timestamp().await?;
    update!(SyncRun::query().filter(SyncRun::id.eq(run.id)) {
        status: "running",
        current_phase: Some(first.value()),
        started_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    run.status = "running".into();
    run.current_phase = Some(first.value());
    run.started_at = Some(now);
    dispatch_phase(&run, first).await
}

/// `expandPipelineAfterImport()`: once the import's rows exist, the run's phases become
/// `[Import, ...resolved..., SyncCompleted]`. The Import phase is completed by the caller.
pub async fn expand_after_import(run_id: i64, playlist_id: i64) -> laravel::Result<()> {
    let phases = resolve_pipeline(playlist_id).await?;
    let values: Vec<String> = std::iter::once(Phase::Import).chain(phases).map(Phase::value).collect();
    update!(SyncRun::query().filter(SyncRun::id.eq(run_id)) {
        phases: json!(values),
        updated_at: Some(timestamp().await?),
    })
    .await?;
    Ok(())
}

/// `buildPipeline()`: a pending run of the resolved phases, for an import that started
/// without one. Its id, for [`start_run`].
pub async fn build_pipeline(playlist_id: i64, user_id: Option<i64>, trigger: &str) -> laravel::Result<i64> {
    let phases: Vec<String> = resolve_pipeline(playlist_id)
        .await?
        .into_iter()
        .map(Phase::value)
        .collect();
    let now = timestamp().await?;
    db::table("sync_runs")
        .insert_get_id(
            Values::new()
                .set("playlist_id", playlist_id)
                .set("user_id", user_id)
                .set("trigger", trigger)
                .set("status", "pending")
                .set("phases", json!(phases))
                .set("phase_statuses", json!({}))
                .set("context", json!({ "playlist_id": playlist_id, "user_id": user_id }))
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await
}

/// The playlist settings `resolvePipeline()` reads.
#[derive(db::FromRow)]
struct PipelineSettings {
    auto_probe_vod_streams: Option<bool>,
    auto_probe_vod_streams_include_disabled: Option<bool>,
    auto_fetch_vod_metadata: Option<bool>,
    auto_fetch_series_metadata: Option<bool>,
    find_replace_rules: Option<Value>,
    sort_alpha_config: Option<Value>,
    channel_enable_rules: Option<Value>,
    auto_merge_channels_enabled: Option<bool>,
    auto_merge_config: Option<Value>,
    auto_probe_streams: Option<bool>,
    auto_sync_vod_stream_files: Option<bool>,
    auto_sync_series_stream_files: Option<bool>,
    auto_sync_to_custom_config: Option<Value>,
    dynamic_groups_config: Option<Value>,
}

/// `resolvePipeline()`: the phases after the import, from the playlist's settings and the
/// content it now has, ending with SyncCompleted.
pub async fn resolve_pipeline(playlist_id: i64) -> laravel::Result<Vec<Phase>> {
    let settings = GeneralSettings::load().await?;
    let Some(playlist): Option<PipelineSettings> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select([
            "auto_probe_vod_streams",
            "auto_probe_vod_streams_include_disabled",
            "auto_fetch_vod_metadata",
            "auto_fetch_series_metadata",
            "find_replace_rules",
            "sort_alpha_config",
            "channel_enable_rules",
            "auto_merge_channels_enabled",
            "auto_merge_config",
            "auto_probe_streams",
            "auto_sync_vod_stream_files",
            "auto_sync_series_stream_files",
            "auto_sync_to_custom_config",
            "dynamic_groups_config",
        ])
        .first()
        .await?
    else {
        return Ok(vec![Phase::SyncCompleted]);
    };
    let on = |flag: Option<bool>| flag.unwrap_or(false);
    let channels = || db::table("channels").filter(col("playlist_id").eq(playlist_id));
    let series = || db::table("series").filter(col("playlist_id").eq(playlist_id));

    let has_vod = channels()
        .filter(col("enabled").eq(true) & col("is_vod").eq(true))
        .exists()
        .await?;
    let has_series = series().filter(col("enabled").eq(true)).exists().await?;
    // Disabled series linked as another playlist's failover still need their episodes
    let has_series_to_fetch = has_series
        || series()
            .filter(db::exists(
                db::table("series_failovers").filter(col("series_failovers.series_failover_id").eq(col("series.id"))),
            ))
            .exists()
            .await?;

    let tmdb_enabled = settings.bool("tmdb_auto_lookup_on_import", false);
    let lookup_scope = settings
        .string("tmdb_auto_lookup_all_new")
        .unwrap_or_else(|| "enabled".into());
    let has_new_vod = lookup_scope != "enabled"
        && channels()
            .filter(col("new").eq(true) & col("is_vod").eq(true))
            .exists()
            .await?;
    let has_new_series = lookup_scope != "enabled" && series().filter(col("new").eq(true)).exists().await?;

    // Group 1: metadata and probes. Each probe phase probes only its own content type
    let auto_probe_vod = on(playlist.auto_probe_vod_streams);
    let probe_includes_disabled = on(playlist.auto_probe_vod_streams_include_disabled);
    let probe_vod = auto_probe_vod
        && (has_vod || (probe_includes_disabled && channels().filter(col("is_vod").eq(true)).exists().await?));
    let probe_series = auto_probe_vod
        && (has_series
            || (has_vod
                && db::table("episodes")
                    .filter(col("playlist_id").eq(playlist_id))
                    .when(!probe_includes_disabled, |query| query.filter(col("enabled").eq(true)))
                    .exists()
                    .await?));

    let mut phases = Vec::new();
    if has_vod || probe_vod {
        if has_vod && on(playlist.auto_fetch_vod_metadata) {
            phases.push(Phase::VodMetadata);
        }
        if probe_vod {
            phases.push(Phase::VodProbe);
        }
    }
    if has_series_to_fetch || probe_series {
        if has_series_to_fetch && on(playlist.auto_fetch_series_metadata) {
            phases.push(Phase::SeriesMetadata);
        }
        if probe_series {
            phases.push(Phase::SeriesProbe);
        }
    }

    // Group 2: find & replace and the live housekeeping, before TMDB searches cleaned titles
    if has_enabled_rule(playlist.find_replace_rules.as_ref()) || has_enabled_rule(playlist.sort_alpha_config.as_ref()) {
        phases.push(Phase::FindReplace);
    }
    if has_enabled_rule(playlist.channel_enable_rules.as_ref()) {
        phases.push(Phase::ChannelEnableRules);
    }
    let merges = |key: &str| {
        playlist
            .auto_merge_config
            .as_ref()
            .and_then(|config| config.get(key))
            .is_some_and(crate::support::json::truthy)
    };
    if on(playlist.auto_merge_channels_enabled) || merges("merge_vod") {
        phases.push(Phase::ChannelMerge);
    }
    if on(playlist.auto_probe_streams) {
        phases.push(Phase::LiveProbe);
    }

    // Group 3: TMDB, then what needs its ids (series merge, media source matching)
    if tmdb_enabled {
        if has_vod || has_new_vod {
            phases.push(Phase::VodTmdb);
        }
        if has_series || has_new_series {
            phases.push(Phase::SeriesTmdb);
        }
    }
    if merges("merge_series") {
        phases.push(Phase::SeriesMerge);
    }
    if (has_vod || has_series) && crate::media::source_match::uses_matches(playlist_id).await? {
        phases.push(Phase::MediaSourceMatch);
    }

    // Group 4: STRM files, after find & replace so filenames carry corrected titles
    let strm = |enabled: bool, plain: Phase, post_probe: Phase| -> Option<Phase> {
        enabled.then_some(if auto_probe_vod { post_probe } else { plain })
    };
    if has_vod {
        phases.extend(strm(
            on(playlist.auto_sync_vod_stream_files),
            Phase::VodStrm,
            Phase::VodStrmPostProbe,
        ));
    }
    if has_series {
        phases.extend(strm(
            on(playlist.auto_sync_series_stream_files),
            Phase::SeriesStrm,
            Phase::SeriesStrmPostProbe,
        ));
    }
    if has_enabled_rule(playlist.auto_sync_to_custom_config.as_ref()) {
        phases.push(Phase::CustomPlaylistSync);
    }
    if (has_vod || has_series) && has_enabled_rule(playlist.dynamic_groups_config.as_ref()) {
        phases.push(Phase::DynamicGroups);
    }
    phases.push(Phase::SyncCompleted);
    Ok(phases)
}

/// `hasEnabledRule()`: a rule with `enabled` set.
fn has_enabled_rule(rules: Option<&Value>) -> bool {
    let enabled = |rule: &Value| rule.get("enabled").is_some_and(crate::support::json::truthy);
    match rules {
        Some(Value::Array(rules)) => rules.iter().any(enabled),
        Some(Value::Object(rules)) => rules.values().any(enabled),
        _ => false,
    }
}

/// What `completePhase()` leaves to do once its transaction commits.
#[derive(Debug, PartialEq)]
pub enum Step {
    Dispatch(Phase),
    Finish,
}

/// `SyncPipelineService::completePhase()`: marks `phase` of a running run completed and
/// dispatches the next pending phase, or finishes the run. A run that isn't running, a phase
/// outside its plan and a phase already complete are ignored.
pub async fn complete_phase(run_id: i64, phase: Phase) -> laravel::Result<()> {
    let Some((run, step)) = advance(run_id, phase).await? else {
        return Ok(());
    };
    match step {
        Step::Finish => finish(run).await,
        Step::Dispatch(next) => dispatch_phase(&run, next).await,
    }
}

/// `completePhase()`'s transaction: the run's row locked, so two completions of one phase
/// can't both pass the guards and dispatch the next phase twice. Returns the run as it was
/// written and what's left to do.
pub async fn advance(run_id: i64, phase: Phase) -> laravel::Result<Option<(SyncRun, Step)>> {
    let at = app_time::iso8601(&GeneralSettings::load().await?.timezone());
    let now = timestamp().await?;
    db::transaction(async |_| {
        let run = SyncRun::query()
            .filter(SyncRun::id.eq(run_id))
            .lock_for_update()
            .first()
            .await?;
        let Some(mut run) = run.filter(SyncRun::is_running) else {
            return Ok(None);
        };
        if !run.plans(phase) {
            tracing::warn!(
                run = run_id,
                phase = phase.value(),
                "SyncPipeline: Phase not in run plan. Ignoring."
            );
            return Ok(None);
        }
        if run.is_phase_complete(phase) {
            tracing::warn!(
                run = run_id,
                phase = phase.value(),
                "SyncPipeline: Phase already completed. Ignoring duplicate."
            );
            return Ok(None);
        }

        run.mark_phase(phase, "completed", &at);
        tracing::info!(run = run_id, phase = phase.value(), "SyncPipeline: Phase completed.");
        let step = match run.next_pending_phase() {
            None | Some(Phase::SyncCompleted) => Step::Finish,
            Some(next) => {
                run.current_phase = Some(next.value());
                Step::Dispatch(next)
            }
        };
        write_phases(&run, now).await?;
        Ok(Some((run, step)))
    })
    .await
}

/// `dispatchPhase()`: the phase's jobs, for the run's playlist. A run whose playlist is gone
/// fails.
pub async fn dispatch_phase(run: &SyncRun, phase: Phase) -> laravel::Result<()> {
    let Some(playlist) = run_playlist(run).await? else {
        return Ok(());
    };
    tracing::info!(run = run.id, phase = phase.value(), "SyncPipeline: Dispatching phase.");
    let context = json!({"sync_run_id": run.id});
    let timezone = Some(GeneralSettings::load().await?.timezone_name());
    match phase {
        // Driven by the import's own jobs
        Phase::Import => {}
        Phase::SyncCompleted => Box::pin(finish(run.clone())).await?,
        Phase::FindReplace => {
            let (rules, sort_rules) = playlist_rules(playlist.id).await?;
            if rules.iter().any(|rule| rule.enabled) || sort_rules.iter().any(|rule| rule.enabled) {
                RunFindReplaceRules {
                    playlist_id: playlist.id,
                    user_id: playlist.user_id.unwrap_or_default(),
                    rules,
                    sort_rules,
                    timezone,
                    context,
                }
                .dispatch()
                .await?;
            } else {
                CompleteSyncPhase {
                    sync_run_id: run.id,
                    phase,
                }
                .dispatch()
                .await?;
            }
        }
        Phase::ChannelEnableRules => {
            RunChannelEnableRules {
                playlist_id: playlist.id,
                rules: rules_column(playlist.id, "channel_enable_rules").await?,
                timezone,
                context,
            }
            .dispatch()
            .await?;
        }
        Phase::VodProbe | Phase::SeriesProbe => {
            let settings = GeneralSettings::load().await?;
            ProbeVodStreams {
                options: vod_probe_options(playlist.id, phase == Phase::SeriesProbe, &settings).await?,
                timezone,
                context,
            }
            .dispatch()
            .await?;
        }
        Phase::VodMetadata => crate::media::vod_sync::start(&playlist, run.id, timezone).await?,
        Phase::SeriesMetadata => crate::media::series_sync::start(&playlist, run.id, timezone).await?,
        Phase::VodTmdb | Phase::SeriesTmdb => {
            crate::media::tmdb_sync::start(&playlist, run.id, phase, timezone).await?
        }
        Phase::VodStrm | Phase::VodStrmPostProbe => {
            let settings = GeneralSettings::load().await?;
            let Some(options) = vod_strm_options(&playlist, &settings).await? else {
                Box::pin(fail(run.clone(), "Playlist owner not found")).await?;
                return Ok(());
            };
            SyncVodStrm {
                options,
                timezone,
                context: strm_context(run.id, phase),
            }
            .dispatch()
            .await?;
        }
        Phase::SeriesStrm | Phase::SeriesStrmPostProbe => {
            let settings = GeneralSettings::load().await?;
            SyncSeriesStrm {
                options: series_strm_options(&playlist, &settings).await?,
                timezone,
                context: strm_context(run.id, phase),
            }
            .dispatch()
            .await?;
        }
        Phase::ChannelMerge => {
            let (enabled, deactivate_failover, config) = auto_merge_columns(playlist.id).await?;
            let merge = auto_merge(&playlist, deactivate_failover, &config);
            let mut merges = Vec::new();
            if enabled {
                merges.push(merge.channel_merge("live"));
            }
            if merge.merges_vod() {
                merges.push(merge.channel_merge("vod"));
            }
            if merges.is_empty() {
                // No merge work: the phase is done
                CompleteSyncPhase {
                    sync_run_id: run.id,
                    phase,
                }
                .dispatch()
                .await?;
            } else {
                MergePlaylistChannels {
                    playlist_id: playlist.id,
                    merges,
                    timezone,
                    context,
                }
                .dispatch()
                .await?;
            }
        }
        Phase::SeriesMerge => {
            let (_, deactivate_failover, config) = auto_merge_columns(playlist.id).await?;
            match auto_merge(&playlist, deactivate_failover, &config).series_merge() {
                Some(merge) => {
                    MergePlaylistSeries {
                        playlist_id: playlist.id,
                        merge,
                        timezone,
                        context,
                    }
                    .dispatch()
                    .await?;
                }
                None => {
                    CompleteSyncPhase {
                        sync_run_id: run.id,
                        phase,
                    }
                    .dispatch()
                    .await?;
                }
            }
        }
        Phase::LiveProbe => {
            // The recurring scrubbers run alongside the probe: each is an orchestrator of its
            // own, so nothing waits for them
            let scrubbers = ChannelScrubber::query()
                .filter(ChannelScrubber::playlist_id.eq(playlist.id) & ChannelScrubber::recurring.eq(true))
                .order_by(ChannelScrubber::id.asc())
                .pluck(ChannelScrubber::id)
                .await?;
            for scrubber_id in scrubbers {
                crate::jobs::ProcessChannelScrubber {
                    channel_scrubber_id: scrubber_id,
                }
                .dispatch()
                .await?;
            }
            match live_probe_options(playlist.id, &GeneralSettings::load().await?).await? {
                Some(options) => {
                    ProbeLiveStreams {
                        options,
                        timezone,
                        context,
                    }
                    .dispatch()
                    .await?;
                }
                // `auto_probe_streams` was turned off after the phase was planned
                None => {
                    CompleteSyncPhase {
                        sync_run_id: run.id,
                        phase,
                    }
                    .dispatch()
                    .await?;
                }
            }
        }
        Phase::DynamicGroups => crate::media::dynamic_groups::start(playlist.id, Some(run.id)).await?,
        Phase::CustomPlaylistSync => crate::custom_playlist::auto_sync::start(&playlist, run).await?,
        Phase::MediaSourceMatch => {
            MatchPlaylistMediaSources {
                playlist_id: playlist.id,
                timezone,
                context,
            }
            .dispatch()
            .await?;
        }
    }
    Ok(())
}

/// The run's playlist (`context['playlist_id']`), or the run failed for it.
pub async fn run_playlist(run: &SyncRun) -> laravel::Result<Option<Playlist>> {
    let playlist_id = run.context_playlist_id().unwrap_or(run.playlist_id);
    let playlist = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?;
    if playlist.is_none() {
        tracing::error!(
            run = run.id,
            playlist = playlist_id,
            "SyncPipeline: Playlist not found. Failing run."
        );
        fail(run.clone(), &format!("Playlist {playlist_id} not found")).await?;
    }
    Ok(playlist)
}

/// `finish()`: the run completed at its Sync Completed phase, then `SyncCompleted` for its
/// playlist.
pub async fn finish(run: SyncRun) -> laravel::Result<()> {
    let playlist_id = finish_row(run).await?;
    if let Some((run_id, playlist_id)) = playlist_id {
        crate::jobs::SyncCompleted {
            model: crate::playlist::sync_listener::Synced::Playlist,
            id: playlist_id,
            sync_run_id: Some(run_id),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

/// `finish()`'s writes. Returns the run and its playlist when the playlist still exists.
pub async fn finish_row(mut run: SyncRun) -> laravel::Result<Option<(i64, i64)>> {
    let at = app_time::iso8601(&GeneralSettings::load().await?.timezone());
    let now = timestamp().await?;
    run.mark_phase(Phase::SyncCompleted, "completed", &at);
    write_phases(&run, now).await?;
    update!(SyncRun::query().filter(SyncRun::id.eq(run.id)) {
        status: "completed",
        finished_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    tracing::info!(run = run.id, "SyncPipeline: Run completed.");

    let playlist_id = run.context_playlist_id().unwrap_or(run.playlist_id);
    let exists = Playlist::query().filter(Playlist::id.eq(playlist_id)).exists().await?;
    Ok(exists.then_some((run.id, playlist_id)))
}

/// `fail()`: the current phase (if any) marked failed, and the run failed with `reason`.
pub async fn fail(mut run: SyncRun, reason: &str) -> laravel::Result<()> {
    let at = app_time::iso8601(&GeneralSettings::load().await?.timezone());
    let now = timestamp().await?;
    if let Some(phase) = run.current_phase.as_deref().and_then(Phase::from_value) {
        run.mark_phase(phase, "failed", &at);
        write_phases(&run, now).await?;
    }
    update!(SyncRun::query().filter(SyncRun::id.eq(run.id)) {
        status: "failed",
        finished_at: Some(now),
        progress_message: Some(reason.to_owned()),
        updated_at: Some(now),
    })
    .await?;
    tracing::error!(run = run.id, reason, "SyncPipeline: Run failed.");
    Ok(())
}

/// A phase chain's `->catch()`: fails the run while it's still running.
pub async fn fail_running(run_id: i64, reason: &str) -> laravel::Result<()> {
    let run = SyncRun::query().filter(SyncRun::id.eq(run_id)).first().await?;
    match run.filter(SyncRun::is_running) {
        Some(run) => fail(run, reason).await,
        None => Ok(()),
    }
}

/// `markPhase()`'s write: the statuses and the current phase.
async fn write_phases(run: &SyncRun, now: Timestamp) -> laravel::Result<()> {
    update!(SyncRun::query().filter(SyncRun::id.eq(run.id)) {
        phase_statuses: run.phase_statuses.clone(),
        current_phase: run.current_phase.clone(),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// Now as the editor writes `timestamp(0)` columns.
async fn timestamp() -> laravel::Result<Timestamp> {
    Ok(app_time::to_second(app_time::now(
        &GeneralSettings::load().await?.timezone(),
    )))
}

pub(crate) async fn playlist_rules(
    playlist_id: i64,
) -> laravel::Result<(
    Vec<crate::playlist::rules::FindReplaceRule>,
    Vec<crate::playlist::rules::SortRule>,
)> {
    Ok((
        rules_column(playlist_id, "find_replace_rules").await?,
        rules_column(playlist_id, "sort_alpha_config").await?,
    ))
}

/// `dispatchLiveProbe()`'s `ProbeChannelStreams::rustOptions()`: the playlist's live probe
/// settings, or none when `auto_probe_streams` is off.
pub(crate) async fn live_probe_options(
    playlist_id: i64,
    settings: &GeneralSettings,
) -> laravel::Result<Option<LiveOptions>> {
    let (enabled, only_unprobed, include_disabled, timeout, use_batching) = db::table("playlists")
        .select([
            "auto_probe_streams",
            "auto_probe_streams_only_unprobed",
            "auto_probe_streams_include_disabled",
            "probe_timeout",
            "probe_use_batching",
        ])
        .filter(col("id").eq(playlist_id))
        .first::<(Option<bool>, Option<bool>, Option<bool>, Option<i16>, Option<bool>)>()
        .await?
        .unwrap_or_default();
    if !enabled.unwrap_or(false) {
        return Ok(None);
    }
    Ok(Some(LiveOptions {
        playlist_id,
        channel_ids: None,
        only_unprobed: only_unprobed.unwrap_or(true),
        include_disabled: include_disabled.unwrap_or(false),
        probe_timeout: u64::try_from(timeout.unwrap_or(15)).unwrap_or(0),
        use_batching: use_batching.unwrap_or(false),
        batch_concurrency: crate::config::editor().queue_max_processes(),
        throttle: crate::playlist::xtream_connection::provider_throttle(settings),
    }))
}

/// `dispatchProbe()`'s `ProbeStreams::rustOptions()`: the playlist's VOD probe settings, its
/// VOD channels or (`is_series_probe`) its episodes.
pub(crate) async fn vod_probe_options(
    playlist_id: i64,
    is_series_probe: bool,
    settings: &GeneralSettings,
) -> laravel::Result<VodOptions> {
    let (timeout, use_batching, only_unprobed, include_disabled, retry_days, failure_threshold, scope) =
        db::table("playlists")
            .select([
                "probe_timeout",
                "probe_use_batching",
                "auto_probe_vod_streams_only_unprobed",
                "auto_probe_vod_streams_include_disabled",
                "auto_probe_vod_streams_retry_failed_days",
                "auto_probe_vod_streams_failure_threshold",
                "auto_probe_series_scope",
            ])
            .filter(col("id").eq(playlist_id))
            .first::<(
                Option<i16>,
                Option<bool>,
                Option<bool>,
                Option<bool>,
                Option<i16>,
                Option<i16>,
                Option<String>,
            )>()
            .await?
            .unwrap_or_default();
    Ok(VodOptions {
        playlist_id,
        is_series_probe,
        only_unprobed: only_unprobed.unwrap_or(true),
        include_disabled: include_disabled.unwrap_or(false),
        retry_failed_after_days: i64::from(retry_days.unwrap_or(7)).max(0),
        failure_threshold: i64::from(failure_threshold.unwrap_or(0)),
        // `SeriesProbeScope::groupColumn()`
        series_group_column: match scope.as_deref() {
            Some("season") => Some("season_id".to_owned()),
            Some("series") => Some("series_id".to_owned()),
            _ => None,
        },
        probe_timeout: u64::try_from(timeout.unwrap_or(15)).unwrap_or(0),
        use_batching: use_batching.unwrap_or(false),
        batch_concurrency: crate::config::editor().queue_max_processes(),
        throttle: crate::playlist::xtream_connection::provider_throttle(settings),
        channel_ids: None,
        episode_ids: None,
    })
}

/// `auto_merge_channels_enabled`, `auto_merge_deactivate_failover` and `auto_merge_config`
/// (`?? []`).
pub(crate) async fn auto_merge_columns(playlist_id: i64) -> laravel::Result<(bool, bool, Value)> {
    let (enabled, deactivate_failover, config) = db::table("playlists")
        .select([
            "auto_merge_channels_enabled",
            "auto_merge_deactivate_failover",
            "auto_merge_config",
        ])
        .filter(col("id").eq(playlist_id))
        .first::<(Option<bool>, Option<bool>, Option<Value>)>()
        .await?
        .unwrap_or_default();
    Ok((
        enabled.unwrap_or(false),
        deactivate_failover.unwrap_or(false),
        config.unwrap_or_else(|| json!([])),
    ))
}

pub(crate) fn auto_merge<'a>(playlist: &Playlist, deactivate_failover: bool, config: &'a Value) -> AutoMerge<'a> {
    AutoMerge {
        playlist_id: playlist.id,
        user_id: playlist.user_id.unwrap_or_default(),
        config,
        deactivate_failover,
    }
}

/// The STRM phases' context: the post-probe passes don't notify.
fn strm_context(run_id: i64, phase: Phase) -> Value {
    let notify = matches!(phase, Phase::VodStrm | Phase::SeriesStrm);
    json!({"sync_run_id": run_id, "completion_phase": phase.value(), "notify": notify})
}

/// `SyncVodStrmFiles::rustOptions()` for a whole playlist, or none when its owner is gone
/// (PHP's `findOrFail()` throws there).
pub(crate) async fn vod_strm_options(
    playlist: &Playlist,
    settings: &GeneralSettings,
) -> laravel::Result<Option<strm_sync::VodOptions>> {
    let Some(prefix) = proxy_url_prefix(playlist, settings, "movie").await? else {
        return Ok(None);
    };
    let (stream_file_settings, naming_settings) = stream_file_settings().await?;
    Ok(Some(strm_sync::VodOptions {
        playlist_id: playlist.id,
        user_id: playlist.user_id,
        global_setting_id: setting_id(settings, "default_vod_stream_file_setting_id"),
        stream_file_settings,
        naming_settings,
        legacy_settings: legacy_strm_settings(
            settings,
            &[
                ("enabled", Some("vod_stream_file_sync_enabled"), json!(false)),
                ("url_type", None, json!("proxy")),
                (
                    "include_season",
                    Some("vod_stream_file_sync_include_season"),
                    json!(true),
                ),
                (
                    "path_structure",
                    Some("vod_stream_file_sync_path_structure"),
                    json!(["group"]),
                ),
                (
                    "filename_metadata",
                    Some("vod_stream_file_sync_filename_metadata"),
                    json!([]),
                ),
                (
                    "tmdb_id_format",
                    Some("vod_stream_file_sync_tmdb_id_format"),
                    json!("square"),
                ),
                (
                    "clean_special_chars",
                    Some("vod_stream_file_sync_clean_special_chars"),
                    json!(false),
                ),
                (
                    "remove_consecutive_chars",
                    Some("vod_stream_file_sync_remove_consecutive_chars"),
                    json!(false),
                ),
                (
                    "replace_char",
                    Some("vod_stream_file_sync_replace_char"),
                    json!("space"),
                ),
                ("name_filter_enabled", None, json!(false)),
                ("name_filter_patterns", None, json!([])),
                ("generate_nfo", Some("vod_stream_file_sync_generate_nfo"), json!(false)),
            ],
        ),
        legacy_sync_location: settings.string("vod_stream_file_sync_location"),
        proxy_url_prefix: prefix,
        prefer_media_server_sources: playlist.prefer_media_server_sources,
        channel_ids: None,
    }))
}

/// `SyncSeriesStrmFiles::rustOptions()` for a whole playlist.
pub(crate) async fn series_strm_options(
    playlist: &Playlist,
    settings: &GeneralSettings,
) -> laravel::Result<SeriesOptions> {
    let (stream_file_settings, naming_settings) = stream_file_settings().await?;
    Ok(SeriesOptions {
        playlist_id: playlist.id,
        user_id: playlist.user_id.unwrap_or_default(),
        global_setting_id: setting_id(settings, "default_series_stream_file_setting_id"),
        stream_file_settings,
        naming_settings,
        legacy_settings: legacy_strm_settings(
            settings,
            &[
                ("enabled", Some("stream_file_sync_enabled"), json!(false)),
                ("url_type", None, json!("proxy")),
                (
                    "include_category",
                    Some("stream_file_sync_include_category"),
                    json!(true),
                ),
                ("include_series", Some("stream_file_sync_include_series"), json!(true)),
                ("include_season", Some("stream_file_sync_include_season"), json!(true)),
                (
                    "path_structure",
                    Some("stream_file_sync_path_structure"),
                    json!(["category", "series", "season"]),
                ),
                (
                    "filename_metadata",
                    Some("stream_file_sync_filename_metadata"),
                    json!([]),
                ),
                (
                    "tmdb_id_format",
                    Some("stream_file_sync_tmdb_id_format"),
                    json!("square"),
                ),
                ("tmdb_id_apply_to", None, json!("episodes")),
                (
                    "clean_special_chars",
                    Some("stream_file_sync_clean_special_chars"),
                    json!(false),
                ),
                (
                    "remove_consecutive_chars",
                    Some("stream_file_sync_remove_consecutive_chars"),
                    json!(false),
                ),
                ("replace_char", Some("stream_file_sync_replace_char"), json!("space")),
                ("name_filter_enabled", None, json!(false)),
                ("name_filter_patterns", None, json!([])),
                ("generate_nfo", Some("stream_file_sync_generate_nfo"), json!(false)),
            ],
        ),
        legacy_sync_location: settings.string("stream_file_sync_location"),
        proxy_url_prefix: proxy_url_prefix(playlist, settings, "series").await?,
        prefer_media_server_sources: playlist.prefer_media_server_sources,
        series_ids: None,
    })
}

/// `getBaseUrl("/{kind}/{owner}/{password}/")`, or none without an owner.
async fn proxy_url_prefix(
    playlist: &Playlist,
    settings: &GeneralSettings,
    kind: &str,
) -> laravel::Result<Option<String>> {
    let Some(owner) = (match playlist.user_id {
        Some(user_id) => db::table("users")
            .filter(col("id").eq(user_id))
            .value::<Option<String>>("name")
            .await?
            .flatten(),
        None => None,
    }) else {
        return Ok(None);
    };
    let (mode, secret) = db::table("playlists")
        .select(["default_auth_mode", "internal_auth_secret"])
        .filter(col("id").eq(playlist.id))
        .first::<(Option<String>, Option<String>)>()
        .await?
        .unwrap_or_default();
    let password = internal_auth_password(&playlist.uuid, mode.as_deref(), secret.as_deref());
    Ok(Some(get_base_url(settings, &format!("/{kind}/{owner}/{password}/"))))
}

/// Every stream file setting as `toSyncSettings()`, and its raw naming fields, by id.
async fn stream_file_settings() -> laravel::Result<(
    std::collections::HashMap<String, serde_json::Map<String, Value>>,
    std::collections::HashMap<String, serde_json::Map<String, Value>>,
)> {
    let settings = StreamFileSetting::query().get().await?;
    Ok((
        settings
            .iter()
            .map(|setting| (setting.id.to_string(), setting.sync_settings()))
            .collect(),
        settings
            .iter()
            .map(|setting| (setting.id.to_string(), setting.naming_settings()))
            .collect(),
    ))
}

/// A `?int` setting.
fn setting_id(settings: &GeneralSettings, name: &str) -> Option<i64> {
    settings.value(name).and_then(Value::as_i64)
}

/// The legacy General Settings' STRM settings: each key's setting (none for a fixed value),
/// else its default.
fn legacy_strm_settings(
    settings: &GeneralSettings,
    keys: &[(&str, Option<&str>, Value)],
) -> serde_json::Map<String, Value> {
    keys.iter()
        .map(|(key, name, default)| {
            let value = name
                .and_then(|name| settings.value(name))
                .cloned()
                .unwrap_or_else(|| default.clone());
            ((*key).to_owned(), value)
        })
        .collect()
}

/// A playlist's rules column (`array_values($playlist->{column} ?? [])`).
async fn rules_column<T: DeserializeOwned>(playlist_id: i64, column: &str) -> laravel::Result<Vec<T>> {
    let rules = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value::<Option<Value>>(column)
        .await?
        .flatten();
    let values = match rules {
        Some(Value::Array(rules)) => rules,
        Some(Value::Object(rules)) => rules.into_iter().map(|(_, rule)| rule).collect(),
        _ => Vec::new(),
    };
    Ok(serde_json::from_value(Value::Array(values))?)
}

/// `isPhaseComplete(SyncRunPhase::Import)`: its status (a legacy string, or the enriched
/// `{status, at}` object) is completed or skipped.
fn import_complete(phase_statuses: &Value) -> bool {
    let status = match phase_statuses.get("import") {
        Some(Value::String(status)) => Some(status.as_str()),
        Some(Value::Object(entry)) => entry.get("status").and_then(Value::as_str),
        _ => None,
    };
    matches!(status, Some("completed" | "skipped"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::import_complete;

    #[test]
    fn reads_both_phase_status_shapes() {
        assert!(import_complete(&json!({"import": "completed"})));
        assert!(import_complete(
            &json!({"import": {"status": "skipped", "at": "2026-12-01T00:00:00Z"}})
        ));
        assert!(!import_complete(&json!({"import": "running"})));
        assert!(!import_complete(&json!({})));
        assert!(!import_complete(&json!([])));
    }
}
