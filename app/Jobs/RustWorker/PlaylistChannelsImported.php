<?php

namespace App\Jobs\RustWorker;

use App\Enums\Status;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessM3uImportComplete;
use App\Models\Playlist;
use App\Services\RustWorker;
use Carbon\Carbon;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-chunks` job once the
 * channels are upserted. Hands an Xtream import's series categories to the worker's
 * `playlist.import-series` job (announcing the series sync as the first series chunk job
 * did), or hands the completion to its `playlist.import-complete` job.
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
                self::announceSeriesSync($playlist);
            }
            app(RustWorker::class)->importPlaylistSeries($playlist, $data['batch_no'], $seriesCategories, $context);
            $job->delete();

            return;
        }

        self::complete($playlist, $data['batch_no'], $context);
        $job->delete();
    }

    /**
     * Hand the import's completion to the Rust worker: its `playlist.import-complete` job does
     * ProcessM3uImportComplete's counts, sync log and cleanup, then PlaylistImportCompleted
     * runs the rest.
     *
     * @param  array<string, mixed>  $context
     */
    public static function complete(Playlist $playlist, string $batchNo, array $context): void
    {
        app(RustWorker::class)->completeImport(self::completionJob($playlist, $batchNo, $context), $context);
    }

    /**
     * The import chain's ProcessM3uImportComplete for this run.
     *
     * @param  array<string, mixed>  $context
     */
    public static function completionJob(Playlist $playlist, string $batchNo, array $context): ProcessM3uImportComplete
    {
        // In the app timezone, as the PHP import's now(): added categories are found by created_at
        $start = Carbon::createFromTimestamp($context['started_at'], date_default_timezone_get());

        // The M3U import's chain ends with the completion job alone, with its defaults
        return ($context['mode'] ?? null) === 'm3u'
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
    }

    /**
     * Notify the user that the series sync is starting and reset its progress before the worker imports
     * the series categories.
     */
    private static function announceSeriesSync(Playlist $playlist): void
    {
        Notification::make()
            ->info()
            ->title('Syncing Series')
            ->body('Syncing series now. This may take a while depending on the number of series your provider offers.')
            ->broadcast($playlist->user)
            ->sendToDatabase($playlist->user);
        $playlist->update([
            'processing' => [
                ...$playlist->processing ?? [],
                'series_processing' => true,
            ],
            'status' => Status::Processing,
            'errors' => null,
            'series_progress' => 0,
        ]);
    }
}
