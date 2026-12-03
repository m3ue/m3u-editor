<?php

namespace App\Services;

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Events\SyncCompleted;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\FetchTmdbIds;
use App\Jobs\MatchMediaServerSources;
use App\Jobs\MergeChannels;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProbeStreams;
use App\Jobs\ProcessChannelScrubber;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\SyncDynamicGroups;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Listeners\SyncListener;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Throwable;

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
     * Mark a run as running and dispatch the first phase.
     */
    public function startRun(SyncRun $run): void
    {
        $first = $run->getNextPendingPhase();

        if ($first === null) {
            $this->finish($run);

            return;
        }

        $run->update([
            'status' => SyncRunStatus::Running->value,
            'current_phase' => $first->value,
            'started_at' => now(),
        ]);

        $this->dispatchPhase($run, $first);
    }

    /**
     * Called by gateway jobs when a phase completes.
     * Marks the phase done and dispatches the next one (or finishes the run).
     */
    public function completePhase(int $syncRunId, SyncRunPhase $phase): void
    {
        // Wrap the read-check-write sequence in a transaction with a row lock so that
        // two workers calling completePhase() simultaneously for the same run cannot
        // both pass the guards and double-dispatch the next phase.
        // Dispatching happens after the transaction commits to avoid sending jobs based
        // on state that could be rolled back.
        $run = null;
        $next = null;
        $shouldFinish = false;

        DB::transaction(function () use ($syncRunId, $phase, &$run, &$next, &$shouldFinish): void {
            $candidate = SyncRun::lockForUpdate()->find($syncRunId);

            // Only allow progression while the run is actively running.
            if (! $candidate || $candidate->status !== SyncRunStatus::Running->value) {
                return;
            }

            // Ignore phases not in this run's plan.
            if (! in_array($phase->value, $candidate->phases ?? [])) {
                Log::warning("SyncPipeline: Phase {$phase->value} not in run {$syncRunId} plan. Ignoring.");

                return;
            }

            // Idempotency: handles retries and any duplicate completion signals.
            if ($candidate->isPhaseComplete($phase)) {
                Log::warning("SyncPipeline: Phase {$phase->value} already completed in run {$syncRunId}. Ignoring duplicate.");

                return;
            }

            $candidate->markPhase($phase, 'completed');

            Log::info("SyncPipeline: Phase completed. run={$syncRunId}, phase={$phase->value}");

            $nextPhase = $candidate->getNextPendingPhase();

            if ($nextPhase === null || $nextPhase === SyncRunPhase::SyncCompleted) {
                $run = $candidate;
                $shouldFinish = true;

                return;
            }

            $candidate->update(['current_phase' => $nextPhase->value]);
            $run = $candidate;
            $next = $nextPhase;
        });

        if ($run === null) {
            return;
        }

        if ($shouldFinish) {
            $this->finish($run);

            return;
        }

        $this->dispatchPhase($run, $next);
    }

    /**
     * Dispatch the job(s) for a given phase.
     */
    public function dispatchPhase(SyncRun $run, SyncRunPhase $phase): void
    {
        $playlistId = $run->context['playlist_id'];
        $playlist = Playlist::find($playlistId);

        if (! $playlist) {
            Log::error("SyncPipeline: Playlist {$playlistId} not found. Failing run {$run->id}.");
            $this->fail($run, "Playlist {$playlistId} not found");

            return;
        }

        Log::info("SyncPipeline: Dispatching phase. run={$run->id}, phase={$phase->value}");

        match ($phase) {
            SyncRunPhase::Import => null, // No-op: Import is driven externally by the ProcessM3uImport job chain.
            SyncRunPhase::VodMetadata => $this->dispatchVodMetadata($run, $playlist),
            SyncRunPhase::VodTmdb => $this->dispatchVodTmdb($run, $playlist),
            SyncRunPhase::VodStrm => $this->dispatchVodStrm($run, $playlist),
            SyncRunPhase::VodProbe => $this->dispatchProbe($run, $playlist, isSeriesProbe: false),
            SyncRunPhase::VodStrmPostProbe => $this->dispatchVodStrmPostProbe($run, $playlist),
            SyncRunPhase::SeriesMetadata => $this->dispatchSeriesMetadata($run, $playlist),
            SyncRunPhase::SeriesTmdb => $this->dispatchSeriesTmdb($run, $playlist),
            SyncRunPhase::SeriesStrm => $this->dispatchSeriesStrm($run, $playlist),
            SyncRunPhase::SeriesProbe => $this->dispatchProbe($run, $playlist, isSeriesProbe: true),
            SyncRunPhase::SeriesStrmPostProbe => $this->dispatchSeriesStrmPostProbe($run, $playlist),
            SyncRunPhase::SeriesMerge => $this->dispatchSeriesMerge($run, $playlist),
            SyncRunPhase::FindReplace => $this->dispatchFindReplace($run, $playlist),
            SyncRunPhase::ChannelEnableRules => $this->dispatchChannelEnableRules($run, $playlist),
            SyncRunPhase::ChannelMerge => $this->dispatchChannelMerge($run, $playlist),
            SyncRunPhase::LiveProbe => $this->dispatchLiveProbe($run, $playlist),
            SyncRunPhase::CustomPlaylistSync => $this->dispatchCustomPlaylistSync($run, $playlist),
            SyncRunPhase::DynamicGroups => $this->dispatchDynamicGroups($run, $playlist),
            SyncRunPhase::MediaSourceMatch => $this->dispatchMediaSourceMatch($run, $playlist),
            SyncRunPhase::SyncCompleted => $this->finish($run),
        };
    }

    // ── Phase dispatchers ────────────────────────────────────────────────────

    private function dispatchVodMetadata(SyncRun $run, Playlist $playlist): void
    {
        dispatch(new ProcessVodChannels(
            playlist: $playlist,
            syncRunId: $run->id,
        ));
    }

    private function dispatchVodTmdb(SyncRun $run, Playlist $playlist): void
    {
        FetchTmdbIds::dispatch(
            vodPlaylistId: $playlist->id,
            lookupScope: $this->resolveLookupScope(),
            user: $playlist->user,
            sendCompletionNotification: false,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::VodTmdb,
        );
    }

    private function dispatchVodStrm(SyncRun $run, Playlist $playlist): void
    {
        $sync = new SyncVodStrmFiles(
            playlist: $playlist,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::VodStrm,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->syncVodStrmFiles($sync, ['sync_run_id' => $run->id, 'completion_phase' => SyncRunPhase::VodStrm->value, 'notify' => $sync->notify]);

            return;
        }

        dispatch($sync);
    }

    private function dispatchVodStrmPostProbe(SyncRun $run, Playlist $playlist): void
    {
        $sync = new SyncVodStrmFiles(
            playlist: $playlist,
            notify: false,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::VodStrmPostProbe,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->syncVodStrmFiles($sync, ['sync_run_id' => $run->id, 'completion_phase' => SyncRunPhase::VodStrmPostProbe->value, 'notify' => $sync->notify]);

            return;
        }

        dispatch($sync);
    }

    private function dispatchProbe(SyncRun $run, Playlist $playlist, bool $isSeriesProbe): void
    {
        $probe = new ProbeStreams(
            playlistId: $playlist->id,
            onlyUnprobed: (bool) ($playlist->auto_probe_vod_streams_only_unprobed ?? true),
            includeDisabled: (bool) ($playlist->auto_probe_vod_streams_include_disabled ?? false),
            syncRunId: $run->id,
            isSeriesProbe: $isSeriesProbe,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->probeVodStreams($playlist, $probe, ['sync_run_id' => $run->id]);

            return;
        }

        dispatch($probe);
    }

    private function dispatchSeriesMetadata(SyncRun $run, Playlist $playlist): void
    {
        dispatch(new ProcessM3uImportSeries(
            playlist: $playlist,
            force: true,
            syncRunId: $run->id,
        ));
    }

    private function dispatchSeriesTmdb(SyncRun $run, Playlist $playlist): void
    {
        FetchTmdbIds::dispatch(
            seriesPlaylistId: $playlist->id,
            lookupScope: $this->resolveLookupScope(),
            user: $playlist->user,
            sendCompletionNotification: false,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::SeriesTmdb,
        );
    }

    private function resolveLookupScope(): string
    {
        return app(GeneralSettings::class)->tmdb_auto_lookup_all_new ?? 'enabled';
    }

    private function dispatchSeriesStrm(SyncRun $run, Playlist $playlist): void
    {
        $sync = new SyncSeriesStrmFiles(
            series: null,
            notify: true,
            playlist_id: $playlist->id,
            user_id: $playlist->user_id,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::SeriesStrm,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->syncSeriesStrmFiles($sync, ['sync_run_id' => $run->id, 'completion_phase' => SyncRunPhase::SeriesStrm->value, 'notify' => true]);

            return;
        }

        dispatch($sync);
    }

    private function dispatchSeriesStrmPostProbe(SyncRun $run, Playlist $playlist): void
    {
        $sync = new SyncSeriesStrmFiles(
            series: null,
            notify: false,
            playlist_id: $playlist->id,
            user_id: $playlist->user_id,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::SeriesStrmPostProbe,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->syncSeriesStrmFiles($sync, ['sync_run_id' => $run->id, 'completion_phase' => SyncRunPhase::SeriesStrmPostProbe->value, 'notify' => false]);

            return;
        }

        dispatch($sync);
    }

    private function dispatchFindReplace(SyncRun $run, Playlist $playlist): void
    {
        // The Rust worker runs the saved rules; its callback continues the phase
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()
            && ($this->hasEnabledRule($playlist->find_replace_rules) || $this->hasEnabledRule($playlist->sort_alpha_config))) {
            $rustWorker->runFindReplaceRules($playlist, ['sync_run_id' => $run->id]);

            return;
        }

        $jobs = [];
        if ($this->hasEnabledRule($playlist->find_replace_rules)) {
            $jobs[] = new RunPlaylistFindReplaceRules($playlist);
        }
        if ($this->hasEnabledRule($playlist->sort_alpha_config)) {
            $jobs[] = new RunPlaylistSortAlpha($playlist);
        }
        $jobs[] = new CompleteSyncPhase($run->id, SyncRunPhase::FindReplace);

        $this->chainOrDispatch($jobs, $run);
    }

    private function dispatchChannelEnableRules(SyncRun $run, Playlist $playlist): void
    {
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->runChannelEnableRules($playlist, ['sync_run_id' => $run->id]);

            return;
        }

        $this->chainOrDispatch([
            new RunPlaylistChannelEnableDisableRules($playlist),
            new CompleteSyncPhase($run->id, SyncRunPhase::ChannelEnableRules),
        ], $run);
    }

    /**
     * Merge Live and VOD channels across failover playlists. Each MergeChannels is
     * a single synchronous job, so they're chained with CompleteSyncPhase to mark
     * the phase done once the merge work returns.
     */
    private function dispatchChannelMerge(SyncRun $run, Playlist $playlist): void
    {
        $mergeJobs = SyncListener::getChannelMergeJobs($playlist);

        // No merge work to do - complete the phase immediately and progress.
        if ($mergeJobs === []) {
            $this->completePhase($run->id, SyncRunPhase::ChannelMerge);

            return;
        }

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->mergeChannels($playlist, $mergeJobs, ['sync_run_id' => $run->id]);

            return;
        }

        $this->chainOrDispatch([
            ...$mergeJobs,
            new CompleteSyncPhase($run->id, SyncRunPhase::ChannelMerge),
        ], $run);
    }

    /**
     * Link series and their episodes across failover playlists. MergeEpisodes is a
     * single synchronous job, chained with CompleteSyncPhase like the channel merge.
     */
    private function dispatchSeriesMerge(SyncRun $run, Playlist $playlist): void
    {
        $mergeJob = SyncListener::getSeriesMergeJob($playlist);

        if (! $mergeJob) {
            $this->completePhase($run->id, SyncRunPhase::SeriesMerge);

            return;
        }

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->mergeSeries($playlist, $mergeJob, ['sync_run_id' => $run->id]);

            return;
        }

        $this->chainOrDispatch([
            $mergeJob,
            new CompleteSyncPhase($run->id, SyncRunPhase::SeriesMerge),
        ], $run);
    }

    /**
     * Run channel scrubbers (fire-and-forget; they run in parallel) and then
     * the live stream probe. ProbeChannelStreamsComplete completes the
     * LiveProbe phase via SyncPipelineService::completePhase() once probing
     * actually finishes.
     *
     * Scrubbers are dispatched here (not chained before the probe) because
     * each scrubber is an orchestrator that returns synchronously after
     * dispatching its own async sub-chain. Chaining wouldn't actually wait
     * for scrubber sub-chunks. This matches the legacy SyncListener semantics.
     */
    private function dispatchLiveProbe(SyncRun $run, Playlist $playlist): void
    {
        // Dispatch any recurring scrubbers in parallel — they don't block the probe.
        $playlist->channelScrubbers()
            ->where('recurring', true)
            ->get()
            ->each(fn ($scrubber) => dispatch(new ProcessChannelScrubber($scrubber->id)));

        // Live probe completes the phase via ProbeChannelStreamsComplete -> completePhase.
        // If auto_probe_streams was toggled off after the phase was queued, short-circuit.
        if (! ($playlist->auto_probe_streams ?? false)) {
            $this->completePhase($run->id, SyncRunPhase::LiveProbe);

            return;
        }

        $probe = new ProbeChannelStreams(
            playlistId: $playlist->id,
            onlyUnprobed: (bool) ($playlist->auto_probe_streams_only_unprobed ?? true),
            includeDisabled: (bool) ($playlist->auto_probe_streams_include_disabled ?? false),
            syncRunId: $run->id,
        );

        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            $rustWorker->probeLiveStreams($playlist, $probe, ['sync_run_id' => $run->id]);

            return;
        }

        dispatch($probe);
    }

    private function dispatchCustomPlaylistSync(SyncRun $run, Playlist $playlist): void
    {
        $rules = collect($playlist->auto_sync_to_custom_config ?? [])
            ->filter(fn (array $rule): bool => $rule['enabled'] ?? false)
            ->filter(function (array $rule): bool {
                if ((int) ($rule['custom_playlist_id'] ?? 0) === 0) {
                    return false;
                }

                return ($rule['group_filter'] ?? 'selected') === 'new_only' || ! empty($rule['groups'] ?? []);
            });

        $jobs = $rules->map(function (array $rule) use ($playlist, $run): ?AutoSyncGroupsToCustomPlaylist {
            $groupFilter = $rule['group_filter'] ?? 'selected';

            if ($groupFilter === 'new_only') {
                $groupType = $rule['type'] === 'vod_groups' ? 'vod' : 'live';
                $groupIds = Group::where('playlist_id', $playlist->id)
                    ->where('type', $groupType)
                    ->where('new', true)
                    // Restored groups are flagged new for the sync log, but only groups created this run count here
                    ->when($run->started_at, fn ($query, $startedAt) => $query->where('created_at', '>=', $startedAt))
                    ->pluck('id')
                    ->map(fn ($id): int => (int) $id)
                    ->all();

                if (empty($groupIds)) {
                    return null;
                }
            } else {
                $groupIds = array_map('intval', (array) ($rule['groups'] ?? []));
            }

            return new AutoSyncGroupsToCustomPlaylist(
                userId: $playlist->user_id,
                playlistId: $playlist->id,
                groupIds: $groupIds,
                customPlaylistId: (int) ($rule['custom_playlist_id'] ?? 0),
                data: [
                    'mode' => $rule['mode'] ?? 'original',
                    'category' => $rule['category'] ?? null,
                    'new_category' => $rule['new_category'] ?? null,
                ],
                type: $rule['type'] === 'series_categories' ? 'series' : 'channel',
                syncMode: $rule['sync_mode'] ?? 'full_sync',
                channelIds: $groupFilter === 'new_only' || $rule['type'] === 'series_categories'
                    ? []
                    : array_map('intval', (array) ($rule['channels'] ?? [])),
                channelNamePatterns: $groupFilter === 'new_only' || $rule['type'] === 'series_categories'
                    ? []
                    : array_values(array_filter((array) ($rule['channel_name_patterns'] ?? []), 'is_string')),
            );
        })->filter()->values()->all();

        if ($jobs !== [] && app(RustWorker::class)->isEnabled()) {
            $this->syncNextCustomPlaylistRule($run->id, $jobs);

            return;
        }

        $jobs[] = new CompleteSyncPhase($run->id, SyncRunPhase::CustomPlaylistSync);

        $this->chainOrDispatch($jobs, $run);
    }

    /**
     * Hand the next Custom Playlist Sync rule to the Rust worker, which queues
     * PlaylistRulesRun back to call this with the rest; complete the phase after the last.
     * The rules run one at a time, as the phase's chain runs them: each resolves its tags
     * and reads the source playlist's config after the previous one pruned it.
     *
     * @param  array<int, AutoSyncGroupsToCustomPlaylist>  $rules
     */
    public function syncNextCustomPlaylistRule(int $runId, array $rules): void
    {
        $run = SyncRun::find($runId);

        $rule = array_shift($rules);
        if ($rule === null) {
            $this->continuePhase([new CompleteSyncPhase($runId, SyncRunPhase::CustomPlaylistSync)], $run);

            return;
        }

        try {
            $options = $rule->rustOptions();
        } catch (Throwable $e) {
            // As the chain's catch() does when the job fails
            if ($run && $run->status === SyncRunStatus::Running->value) {
                $this->fail($run, "Chain job failed: {$e->getMessage()}");
            }

            return;
        }

        app(RustWorker::class)->syncCustomPlaylist($rule->playlistId, $options, [
            'sync_run_id' => $runId,
            'rule' => $rule->arguments(),
            'pending' => array_map(fn (AutoSyncGroupsToCustomPlaylist $pending): array => $pending->arguments(), $rules),
        ]);
    }

    private function dispatchDynamicGroups(SyncRun $run, Playlist $playlist): void
    {
        // SyncDynamicGroups is responsible for signalling completion itself
        // (handles unconfigured TMDB / no rules paths via its finally block),
        // mirroring FetchTmdbIds's behaviour for the same early-return cases.
        $rustWorker = app(RustWorker::class);
        $tmdbConfig = app(TmdbService::class)->rustConfig();
        $rules = SyncDynamicGroups::rustRules($playlist);
        if ($rustWorker->isEnabled() && $tmdbConfig !== null && $rules !== []) {
            $rustWorker->collectDynamicGroupIds($playlist, $tmdbConfig, $rules, ['sync_run_id' => $run->id]);

            return;
        }

        dispatch(new SyncDynamicGroups(
            playlistId: $playlist->id,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::DynamicGroups,
        ));
    }

    private function dispatchMediaSourceMatch(SyncRun $run, Playlist $playlist): void
    {
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->isEnabled()) {
            // MediaSourcesMatched completes the phase whatever the Rust run's outcome
            $rustWorker->matchMediaSources($playlist, ['sync_run_id' => $run->id]);

            return;
        }

        // MatchMediaServerSources is responsible for signalling completion itself
        // (handles the toggle-off / no-eligible-integration paths via its finally
        // block), mirroring SyncDynamicGroups's behaviour.
        dispatch(new MatchMediaServerSources(
            playlistId: $playlist->id,
            syncRunId: $run->id,
            completionPhase: SyncRunPhase::MediaSourceMatch,
        ));
    }

    // ── Helpers ──────────────────────────────────────────────────────────────

    /**
     * Continue a phase the Rust worker started: queue its remaining jobs (ending with
     * CompleteSyncPhase) as the phase would have.
     *
     * @param  array<int, object>  $jobs
     */
    public function continuePhase(array $jobs, ?SyncRun $run = null): void
    {
        $this->chainOrDispatch($jobs, $run);
    }

    private function chainOrDispatch(array $jobs, ?SyncRun $run = null): void
    {
        if (count($jobs) === 1) {
            dispatch($jobs[0]);
        } else {
            $chain = Bus::chain($jobs);

            if ($run) {
                $runId = $run->id;
                $chain->catch(function (Throwable $e) use ($runId): void {
                    $stuckRun = SyncRun::find($runId);
                    if ($stuckRun && $stuckRun->status === SyncRunStatus::Running->value) {
                        $this->fail($stuckRun, "Chain job failed: {$e->getMessage()}");
                    }
                });
            }

            $chain->dispatch();
        }
    }

    private function finish(SyncRun $run): void
    {
        $run->markPhase(SyncRunPhase::SyncCompleted, 'completed');

        $run->update([
            'status' => SyncRunStatus::Completed->value,
            'finished_at' => now(),
            'current_phase' => SyncRunPhase::SyncCompleted->value,
        ]);

        Log::info("SyncPipeline: Run {$run->id} completed.");

        $playlist = Playlist::find($run->context['playlist_id']);
        if ($playlist) {
            event(new SyncCompleted($playlist, 'playlist', $run->id));
        }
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
        // Each probe phase only probes its own content type (ProbeStreams::$isSeriesProbe). When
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
