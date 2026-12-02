<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportComplete;
use App\Models\Playlist;
use Carbon\Carbon;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-chunks` job once the
 * channels are upserted. Queues the rest of the PHP import chain: series discovery, then
 * ProcessM3uImportComplete, with the chain's usual failure handling.
 */
class PlaylistChannelsImported
{
    /**
     * @param  array{playlist_id: int, batch_no: string, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $playlist = Playlist::find($data['playlist_id']);
        $guard = new SkipIfSyncReset(Playlist::class, $data['playlist_id'], $context['queued_at'] ?? microtime(true));

        if ($playlist === null || $guard->wasReset()) {
            Log::info('Skipping Rust playlist import completion: the playlist was deleted or its sync was reset', ['playlist_id' => $data['playlist_id']]);
            $job->delete();

            return;
        }

        if (($context['mode'] ?? null) === 'm3u') {
            // The M3U import's chain ends with the completion job alone
            ProcessM3uImport::dispatchImportChain($playlist, [new ProcessM3uImportComplete(
                userId: $playlist->user_id,
                playlistId: $playlist->id,
                batchNo: $data['batch_no'],
                start: Carbon::createFromTimestamp($context['started_at']),
                maxHit: $context['max_hit'],
                isNew: $context['is_new'],
                syncRunId: $context['sync_run_id'],
            )], $context['sync_run_id'], $guard);
            $job->delete();

            return;
        }

        $seriesCategories = $context['series_categories'] ?? [];
        $jobs = [
            ...ProcessM3uImport::seriesChunkJobs($seriesCategories, $playlist->id, $data['batch_no']),
            new ProcessM3uImportComplete(
                userId: $playlist->user_id,
                playlistId: $playlist->id,
                batchNo: $data['batch_no'],
                start: Carbon::createFromTimestamp($context['started_at']),
                maxHit: false,
                isNew: $context['is_new'],
                runningLiveImport: $context['live_enabled'],
                runningVodImport: $context['vod_enabled'],
                runningSeriesImport: count($seriesCategories) > 0,
                syncRunId: $context['sync_run_id'],
                previousSeriesBatchNo: $context['previous_series_batch_no'],
            ),
        ];

        ProcessM3uImport::dispatchImportChain($playlist, $jobs, $context['sync_run_id'], $guard);
        $job->delete();
    }
}
