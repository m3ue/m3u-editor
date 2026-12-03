<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it rebuilt a playlist's media source
 * matches for the sync pipeline (`playlist.media-source-match`). Completes the Media Source
 * Match phase whatever the outcome, as MatchMediaServerSources' `finally` does; pipeline runs
 * regenerate STRM files in their own later phase. An ad-hoc rebuild (no sync run) that changed
 * the matches queues the playlist's STRM refresh instead.
 */
class MediaSourcesMatched
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array{rebuilt?: array{movies: int, episodes: int, changed: bool}|null, error?: string}, context: array{sync_run_id: ?int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        if (isset($data['result']['error'])) {
            Log::error('MatchMediaServerSources: unhandled error', [
                'playlist_id' => $data['playlist_id'],
                'error' => $data['result']['error'],
            ]);
        }

        $runId = $data['context']['sync_run_id'] ?? null;
        if ($runId !== null) {
            app(SyncPipelineService::class)->completePhase((int) $runId, SyncRunPhase::MediaSourceMatch);
        } elseif ($data['result']['rebuilt']['changed'] ?? false) {
            // An ad-hoc rebuild leaves "original"-url STRM files on the old source otherwise
            Playlist::find($data['playlist_id'])?->dispatchStrmRefresh();
        }

        $job->delete();
    }
}
