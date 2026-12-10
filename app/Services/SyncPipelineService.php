<?php

namespace App\Services;

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Playlist;
use App\Models\SyncRun;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Log;

class SyncPipelineService
{
    /**
     * Create a SyncRun at the very start of an import so the UI has visibility
     * into the sync from kickoff. The pipeline starts with only the [Import]
     * phase; once the import completes and we know which post-import phases
     * will actually run, the Rust worker replaces the phases array with the
     * full resolved plan (`sync_pipeline::expand_after_import()`).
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
     * Called by gateway jobs when a phase completes: the Rust worker marks the phase done and
     * dispatches the next one, or finishes the run (`sync.complete-phase`).
     */
    public function completePhase(int $syncRunId, SyncRunPhase $phase): void
    {
        app(RustWorker::class)->completeSyncPhase($syncRunId, $phase);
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
}
