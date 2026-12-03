<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it rebuilt a playlist's media source
 * matches for the sync pipeline (`playlist.media-source-match`). Completes the Media Source
 * Match phase whatever the outcome, as MatchMediaServerSources' `finally` does; pipeline runs
 * regenerate STRM files in their own later phase.
 */
class MediaSourcesMatched
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array{rebuilt?: array{movies: int, episodes: int, changed: bool}|null, error?: string}, context: array{sync_run_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        if (isset($data['result']['error'])) {
            Log::error('MatchMediaServerSources: unhandled error', [
                'playlist_id' => $data['playlist_id'],
                'error' => $data['result']['error'],
            ]);
        }

        app(SyncPipelineService::class)->completePhase(
            (int) $data['context']['sync_run_id'],
            SyncRunPhase::MediaSourceMatch,
        );

        $job->delete();
    }
}
