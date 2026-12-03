<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\SyncDynamicGroups;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it collected a playlist's Dynamic Group
 * rules' TMDB ids (`playlist.dynamic-group-ids`): runs SyncDynamicGroups with them, which
 * writes the groups and their membership and completes the phase. When the worker failed,
 * SyncDynamicGroups is queued to fetch them itself.
 */
class DynamicGroupIdsCollected
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: ?int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        // A refresh queued outside the pipeline has no run (or phase) to complete
        $runId = $data['context']['sync_run_id'] ?? null;
        $runId = $runId === null ? null : (int) $runId;
        $phase = $runId === null ? null : SyncRunPhase::DynamicGroups;

        if ($data['stage'] === 'failed') {
            Log::warning('SyncDynamicGroups: Rust worker could not collect TMDB ids, fetching them in PHP', [
                'playlist_id' => $data['playlist_id'],
                'error' => $data['result']['message'] ?? null,
            ]);
            $sync = new SyncDynamicGroups(
                playlistId: $data['playlist_id'],
                syncRunId: $runId,
                completionPhase: $phase,
            );
            // Inline outside the pipeline, so it doesn't hand the collection back to the worker
            $runId === null ? $sync->handle() : dispatch($sync);
        } else {
            $ids = [];
            foreach ($data['result']['ids'] ?? [] as $index => $tmdbIds) {
                $ids[(int) $index] = array_map('strval', (array) $tmdbIds);
            }

            (new SyncDynamicGroups(
                playlistId: $data['playlist_id'],
                syncRunId: $runId,
                completionPhase: $phase,
                collectedTmdbIds: $ids,
            ))->handle();
        }

        $job->delete();
    }
}
