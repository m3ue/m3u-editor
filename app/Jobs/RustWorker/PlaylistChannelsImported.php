<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportComplete;
use App\Jobs\ProcessM3uImportSeriesChunk;
use App\Models\Playlist;
use App\Services\RustWorker;
use Carbon\Carbon;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-chunks` job once the
 * channels are upserted. Hands an Xtream import's series categories to the worker's
 * `playlist.import-series` job (announcing the series sync as the first series chunk job
 * did), or queues ProcessM3uImportComplete with the import chain's usual failure handling.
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

        $seriesCategories = $context['series_categories'] ?? [];
        if (($context['mode'] ?? null) !== 'm3u' && $seriesCategories !== []) {
            if ($seriesCategories[0]['category_id']) {
                ProcessM3uImportSeriesChunk::announceSeriesSync($playlist);
            }
            app(RustWorker::class)->importPlaylistSeries($playlist, $data['batch_no'], $seriesCategories, $context);
            $job->delete();

            return;
        }

        self::complete($playlist, $data['batch_no'], $context, $guard);
        $job->delete();
    }

    /**
     * Queue ProcessM3uImportComplete, the last job of the import chain.
     *
     * @param  array<string, mixed>  $context
     */
    public static function complete(Playlist $playlist, string $batchNo, array $context, SkipIfSyncReset $guard): void
    {
        $start = Carbon::createFromTimestamp($context['started_at']);

        // The M3U import's chain ends with the completion job alone, with its defaults
        $completion = ($context['mode'] ?? null) === 'm3u'
            ? new ProcessM3uImportComplete(
                userId: $playlist->user_id,
                playlistId: $playlist->id,
                batchNo: $batchNo,
                start: $start,
                maxHit: $context['max_hit'],
                isNew: $context['is_new'],
                syncRunId: $context['sync_run_id'],
            )
            : new ProcessM3uImportComplete(
                userId: $playlist->user_id,
                playlistId: $playlist->id,
                batchNo: $batchNo,
                start: $start,
                maxHit: false,
                isNew: $context['is_new'],
                runningLiveImport: $context['live_enabled'],
                runningVodImport: $context['vod_enabled'],
                runningSeriesImport: count($context['series_categories'] ?? []) > 0,
                syncRunId: $context['sync_run_id'],
                previousSeriesBatchNo: $context['previous_series_batch_no'],
            );

        ProcessM3uImport::dispatchImportChain($playlist, [$completion], $context['sync_run_id'], $guard);
    }
}
