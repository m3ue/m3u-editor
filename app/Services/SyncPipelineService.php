<?php

namespace App\Services;

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Listeners\SyncListener;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Log;

class SyncPipelineService
{
    /**
     * Create a SyncRun at the very start of an import so the UI has visibility
     * into the sync from kickoff. The pipeline starts with only the [Import]
     * phase; once the import job chain completes and we know which post-import
     * phases will actually run, expandPipelineAfterImport() replaces the
     * phases array with the full resolved plan.
     *
     * If a run is already active for this playlist, the existing run is returned
     * and no new run is created. A cache-backed lock prevents concurrent callers
     * from slipping through the guard simultaneously.
     */
    public function startImport(
        Playlist $playlist,
        string $trigger = 'full_sync',
    ): SyncRun {
        $lockKey = "sync_pipeline_start:{$playlist->id}";

        return Cache::lock($lockKey, 10)->block(5, function () use ($playlist, $trigger): SyncRun {
            $existing = SyncRun::where('playlist_id', $playlist->id)
                ->where('status', SyncRunStatus::Running->value)
                ->latest('started_at')
                ->first();

            if ($existing) {
                // The import phase being complete only means the pipeline has moved
                // past Import — it does not mean the pipeline is dead. A large VOD/series
                // sync can legitimately sit past Import for hours. Only treat the run as
                // stale (pipeline died mid-way: queue clear, worker crash, etc.) when it
                // has also gone quiet: no phase transition on the run itself, and no
                // progress write on the playlist (chunked jobs touch playlist->updated_at
                // periodically, e.g. vod_progress every 10 channels) within the heartbeat
                // window. Otherwise this is a true concurrent dispatch of an actively
                // running pipeline, so return the existing run.
                $heartbeatMinutes = (int) config('dev.sync_run_stale_minutes', 20);
                $lastHeartbeat = $existing->updated_at?->max($playlist->updated_at) ?? $playlist->updated_at;
                $isStale = $existing->isPhaseComplete(SyncRunPhase::Import)
                    && (! $lastHeartbeat || $lastHeartbeat->lt(now()->subMinutes($heartbeatMinutes)));

                if ($isStale) {
                    $existing->update([
                        'status' => SyncRunStatus::Failed->value,
                        'finished_at' => now(),
                    ]);

                    Log::info("SyncPipeline: startImport — stale run {$existing->id} detected (import complete, no heartbeat for {$heartbeatMinutes}+ minutes). Failing and creating fresh run.", [
                        'playlist_id' => $playlist->id,
                        'trigger' => $trigger,
                        'stale_run_id' => $existing->id,
                        'stale_current_phase' => $existing->current_phase,
                        'last_heartbeat' => $lastHeartbeat?->toIso8601String(),
                    ]);
                } else {
                    Log::info("SyncPipeline: startImport skipped — run {$existing->id} already active for playlist {$playlist->id}.", [
                        'existing_run_id' => $existing->id,
                        'trigger' => $trigger,
                        'playlist_id' => $playlist->id,
                    ]);

                    return $existing;
                }
            }

            return SyncRun::create([
                'playlist_id' => $playlist->id,
                'user_id' => $playlist->user_id,
                'trigger' => $trigger,
                'status' => SyncRunStatus::Running->value,
                'current_phase' => SyncRunPhase::Import->value,
                'phases' => [SyncRunPhase::Import->value],
                'phase_statuses' => (object) [],
                'context' => [
                    'playlist_id' => $playlist->id,
                    'user_id' => $playlist->user_id,
                ],
                'started_at' => now(),
            ]);
        });
    }

    /**
     * After the import job chain finishes, resolve the real post-import
     * pipeline (now that channel/series rows exist in the DB) and replace
     * the run's phases with [Import, ...resolved phases..., SyncCompleted].
     *
     * The Import phase itself is NOT yet marked completed here — the caller
     * marks it via completePhase() so dispatch of the next phase happens
     * through the normal pipeline progression path.
     */
    public function expandPipelineAfterImport(
        SyncRun $run,
        Playlist $playlist,
        GeneralSettings $settings,
    ): void {
        $resolved = $this->resolvePipeline($playlist, $settings);

        $phaseValues = array_merge(
            [SyncRunPhase::Import->value],
            array_map(fn (SyncRunPhase $p) => $p->value, $resolved),
        );

        $run->update([
            'phases' => $phaseValues,
        ]);
    }

    /**
     * Build and persist a SyncRun for a full post-import pipeline.
     *
     * Legacy path: used when an import dispatches ProcessM3uImportComplete
     * without a pre-existing SyncRun (e.g. one-off partial actions). Modern
     * full-sync entry points should call startImport() first and pass the
     * resulting SyncRun id through the chain.
     */
    public function buildPipeline(
        Playlist $playlist,
        GeneralSettings $settings,
        string $trigger = 'full_sync',
    ): SyncRun {
        $phases = $this->resolvePipeline($playlist, $settings);
        $phaseValues = array_map(fn (SyncRunPhase $p) => $p->value, $phases);

        return SyncRun::create([
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'trigger' => $trigger,
            'status' => SyncRunStatus::Pending->value,
            'phases' => $phaseValues,
            'phase_statuses' => (object) [],
            'context' => [
                'playlist_id' => $playlist->id,
                'user_id' => $playlist->user_id,
            ],
        ]);
    }

    /**
     * Start a built run: the Rust worker marks it running and dispatches its first pending
     * phase, or finishes it when nothing is pending (`sync.start-run`).
     */
    public function startRun(SyncRun $run): void
    {
        app(RustWorker::class)->startSyncRun($run->id);
    }

    /**
     * Called by gateway jobs when a phase completes: the Rust worker marks the phase done and
     * dispatches the next one, or finishes the run (`sync.complete-phase`).
     */
    public function completePhase(int $syncRunId, SyncRunPhase $phase): void
    {
        app(RustWorker::class)->completeSyncPhase($syncRunId, $phase);
    }

    public function fail(SyncRun $run, string $reason): void
    {
        // Mark the current phase as failed in phase_statuses so the timeline
        // shows the failure point rather than leaving the phase as 'pending'.
        $currentPhase = $run->current_phase;
        if ($currentPhase) {
            $run->markPhase(SyncRunPhase::from($currentPhase), 'failed');
        }

        $run->update([
            'status' => SyncRunStatus::Failed->value,
            'finished_at' => now(),
            'progress_message' => $reason,
        ]);

        Log::error("SyncPipeline: Run {$run->id} failed — {$reason}");
    }

    /**
     * Stop a playlist's in-flight sync when the user resets its status. Its
     * running SyncRun is cancelled, so no further phase is dispatched and the
     * next sync starts a fresh run, and its queued import jobs are skipped
     * (see SkipIfSyncReset).
     */
    public function cancelActiveRuns(Playlist $playlist): void
    {
        SkipIfSyncReset::recordReset($playlist);

        $playlist->syncRuns()
            ->where('status', SyncRunStatus::Running->value)
            ->update([
                'status' => SyncRunStatus::Cancelled->value,
                'finished_at' => now(),
            ]);
    }

    // ── Pipeline builder ─────────────────────────────────────────────────────

    /** @return SyncRunPhase[] */
    private function resolvePipeline(Playlist $playlist, GeneralSettings $settings): array
    {
        $phases = [];

        $hasVod = $playlist->channels()
            ->where([['enabled', true], ['is_vod', true]])
            ->exists();

        $hasSeries = $playlist->series()->where('enabled', true)->exists();

        // Disabled series linked as a failover for another playlist's series still
        // need their episodes fetched, so there is something to fail over to.
        $hasSeriesToFetch = $hasSeries || $playlist->series()->linkedAsFailover()->exists();

        $tmdbEnabled = (bool) $settings->tmdb_auto_lookup_on_import;
        $lookupScope = $settings->tmdb_auto_lookup_all_new ?? 'enabled';

        $hasNewVod = $lookupScope !== 'enabled' && $playlist->channels()
            ->where([['new', true], ['is_vod', true]])
            ->exists();

        $hasNewSeries = $lookupScope !== 'enabled' && $playlist->series()
            ->where('new', true)
            ->exists();

        // Group 1: metadata + probe (TMDB intentionally excluded here).
        //
        // TMDB runs in Group 3, after FindReplace, so that any title-cleaning
        // rules (e.g. stripping "|FR " or "|DE " provider prefixes from series
        // names) are applied before the TMDB search query is constructed.
        //
        // Two paths per content type:
        // 1. Enabled items exist → metadata + probe via resolvePreStrmPhases (tmdbEnabled: false).
        // 2. No enabled items, but new disabled items were imported → no metadata/probe needed;
        //    TMDB-only path is handled in Group 3 below.
        //
        // Each probe phase only probes its own content type (the worker's `is_series_probe`). When
        // only one type has enabled items, the other type's probe phase still runs if it has
        // probe-eligible items (disabled ones under "include disabled", or enabled episodes of
        // disabled series), which is what a single combined probe used to cover.
        $autoProbeVod = (bool) $playlist->auto_probe_vod_streams;
        $probeIncludesDisabled = (bool) ($playlist->auto_probe_vod_streams_include_disabled ?? false);

        $probeVod = $autoProbeVod && ($hasVod || ($probeIncludesDisabled
            && $playlist->channels()->where('is_vod', true)->exists()));

        $probeSeries = $autoProbeVod && ($hasSeries || ($hasVod && $playlist->episodes()
            ->when(! $probeIncludesDisabled, fn ($query) => $query->where('enabled', true))
            ->exists()));

        if ($hasVod || $probeVod) {
            $phases = array_merge($phases, $this->resolvePreStrmPhases(
                metadataEnabled: $hasVod && (bool) $playlist->auto_fetch_vod_metadata,
                probeEnabled: $probeVod,
                metadataPhase: SyncRunPhase::VodMetadata,
                probePhase: SyncRunPhase::VodProbe,
            ));
        }

        if ($hasSeriesToFetch || $probeSeries) {
            $phases = array_merge($phases, $this->resolvePreStrmPhases(
                metadataEnabled: $hasSeriesToFetch && (bool) $playlist->auto_fetch_series_metadata,
                probeEnabled: $probeSeries,
                metadataPhase: SyncRunPhase::SeriesMetadata,
                probePhase: SyncRunPhase::SeriesProbe,
            ));
        }

        // Group 2: find-replace + live housekeeping.
        // Runs after metadata/probe so stream stats are populated, and before
        // TMDB so the search query uses already-cleaned titles.
        $hasFindReplaceWork = $this->hasEnabledRule($playlist->find_replace_rules)
            || $this->hasEnabledRule($playlist->sort_alpha_config);

        if ($hasFindReplaceWork) {
            $phases[] = SyncRunPhase::FindReplace;
        }

        // Enable/disable rules run after FindReplace when present (so they match
        // cleaned titles), and before ChannelMerge/LiveProbe so those phases see
        // the final enabled set.
        if ($this->hasEnabledRule($playlist->channel_enable_rules)) {
            $phases[] = SyncRunPhase::ChannelEnableRules;
        }

        // ChannelMerge and LiveProbe operate on live channels and are independent
        // of TMDB; keep them here alongside FindReplace.
        if (($playlist->auto_merge_channels_enabled ?? false) || SyncListener::mergesVod($playlist)) {
            $phases[] = SyncRunPhase::ChannelMerge;
        }

        if ($playlist->auto_probe_streams ?? false) {
            $phases[] = SyncRunPhase::LiveProbe;
        }

        // Group 3: TMDB (after find-replace so cleaned titles are searched).
        //
        // The lookupScope ('enabled', 'new', 'both') is applied at dispatch time
        // inside dispatchVodTmdb/dispatchSeriesTmdb.
        if ($tmdbEnabled) {
            if ($hasVod || $hasNewVod) {
                $phases[] = SyncRunPhase::VodTmdb;
            }

            if ($hasSeries || $hasNewSeries) {
                $phases[] = SyncRunPhase::SeriesTmdb;
            }
        }

        // Series merge matches series by TMDB/TVDB ID, so it runs after Group 3,
        // and after series metadata so new episodes get linked in the same sync.
        if (SyncListener::mergesSeries($playlist)) {
            $phases[] = SyncRunPhase::SeriesMerge;
        }

        // Media-server source matching: needs the provider TMDB ids from
        // Group 3, and must run before STRM so "original"-url STRM files can
        // use the matched media source. The job completes the phase itself
        // when the toggle is off or no eligible integrations exist.
        if (($hasVod || $hasSeries) && $playlist->prefer_media_server_sources) {
            $phases[] = SyncRunPhase::MediaSourceMatch;
        }

        // Group 4: STRM generation (runs after find-replace so filenames embed corrected titles)
        if ($hasVod) {
            $phases = array_merge($phases, $this->resolveStrmPhases(
                strmEnabled: (bool) $playlist->auto_sync_vod_stream_files,
                probeEnabled: (bool) $playlist->auto_probe_vod_streams,
                strmPhase: SyncRunPhase::VodStrm,
                strmPostProbePhase: SyncRunPhase::VodStrmPostProbe,
            ));
        }

        if ($hasSeries) {
            $phases = array_merge($phases, $this->resolveStrmPhases(
                strmEnabled: (bool) $playlist->auto_sync_series_stream_files,
                probeEnabled: (bool) $playlist->auto_probe_vod_streams,
                strmPhase: SyncRunPhase::SeriesStrm,
                strmPostProbePhase: SyncRunPhase::SeriesStrmPostProbe,
            ));
        }

        if ($this->hasEnabledRule($playlist->auto_sync_to_custom_config)) {
            $phases[] = SyncRunPhase::CustomPlaylistSync;
        }

        // Dynamic TMDB groups: must run after Group 3 (TMDB ids populated)
        // and only when the playlist has any vod/series content to sync. The
        // job no-ops and completes the phase itself when the rule list is
        // empty or TMDB is unconfigured.
        if (($hasVod || $hasSeries) && $this->hasEnabledRule($playlist->dynamic_groups_config)) {
            $phases[] = SyncRunPhase::DynamicGroups;
        }

        $phases[] = SyncRunPhase::SyncCompleted;

        return $phases;
    }

    /**
     * Metadata + probe phases for a single media type — no STRM, no TMDB.
     * TMDB is added separately in resolvePipeline() after FindReplace.
     *
     * @return SyncRunPhase[]
     */
    private function resolvePreStrmPhases(
        bool $metadataEnabled,
        bool $probeEnabled,
        SyncRunPhase $metadataPhase,
        SyncRunPhase $probePhase,
    ): array {
        $phases = [];

        if ($metadataEnabled) {
            $phases[] = $metadataPhase;
        }

        if ($probeEnabled) {
            $phases[] = $probePhase;
        }

        return $phases;
    }

    /**
     * STRM phases for a single media type — no metadata/probe.
     *
     * Kept separate from resolvePreStrmPhases() so resolvePipeline() can place
     * FindReplace between the two groups.
     *
     * @return SyncRunPhase[]
     */
    private function resolveStrmPhases(
        bool $strmEnabled,
        bool $probeEnabled,
        SyncRunPhase $strmPhase,
        SyncRunPhase $strmPostProbePhase,
    ): array {
        if (! $strmEnabled) {
            return [];
        }

        return $probeEnabled
            ? [$strmPostProbePhase]
            : [$strmPhase];
    }

    /**
     * True when the given rules array contains at least one entry with `enabled => true`.
     */
    private function hasEnabledRule(?array $rules): bool
    {
        return collect($rules ?? [])
            ->contains(fn (array $rule): bool => $rule['enabled'] ?? false);
    }
}
