<?php

namespace App\Jobs\RustWorker;

use App\Enums\Status;
use App\Jobs\CreateBackup;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessM3uImport;
use App\Models\Playlist;
use App\Services\RustWorker;
use Carbon\Carbon;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-xtream` job once it
 * has synced an Xtream playlist's groups and staged its channel rows. Runs the editor-side
 * steps, then hands the staged rows back to the worker (after the pre-sync backup, when the
 * playlist wants one), or finishes a preprocessing run.
 */
class PlaylistImportStaged
{
    /**
     * @param  array{playlist_id: int, batch_no: string, deferred: array<string, mixed>, result: array<string, mixed>, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $result = $data['result'];
        $playlist = Playlist::find($data['playlist_id']);

        if ($playlist === null || (new SkipIfSyncReset(Playlist::class, $playlist->id, $context['queued_at'] ?? 0.0))->wasReset()) {
            Log::info('Skipping Rust playlist import: the playlist was deleted or its sync was reset', ['playlist_id' => $data['playlist_id']]);
            if (isset($result['stage_file'])) {
                @unlink($result['stage_file']);
            }
            $job->delete();

            return;
        }

        PlaylistImportDeferred::apply($playlist, $data['deferred']);

        if ($result['outcome'] === 'preprocessed') {
            $this->finishPreprocessing($playlist, $result, $context);
            $job->delete();

            return;
        }

        $chunkOptions = [
            ...$context['chunk_options'],
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'batch_no' => $data['batch_no'],
            'stage_file' => $result['stage_file'],
            'live_chunks' => $result['live_chunks'],
            'vod_chunks' => $result['vod_chunks'],
            'timezone' => date_default_timezone_get(),
            'queued_at' => $context['queued_at'],
        ];
        $chunkContext = [
            ...$context,
            'live_enabled' => $result['live_enabled'],
            'vod_enabled' => $result['vod_enabled'],
            'series_categories' => $result['series_categories'],
            'previous_series_batch_no' => $result['previous_series_batch_no'],
        ];

        if ($context['backup']) {
            // The backup runs first, as the head of the PHP import chain
            ProcessM3uImport::dispatchImportChain($playlist, [
                new CreateBackup(includeFiles: false),
                new StartRustPlaylistChunks($chunkOptions, $chunkContext),
            ], $context['sync_run_id'], new SkipIfSyncReset(Playlist::class, $playlist->id, $context['queued_at'] ?? microtime(true)));
        } else {
            app(RustWorker::class)->importPlaylistChunks($chunkOptions, $chunkContext);
        }

        $job->delete();
    }

    /**
     * The end of processXtreamChannelCollections() when the import only discovered groups.
     *
     * @param  array<string, mixed>  $result
     * @param  array<string, mixed>  $context
     */
    private function finishPreprocessing(Playlist $playlist, array $result, array $context): void
    {
        $completedIn = Carbon::createFromTimestamp($context['started_at'])->diffInSeconds(now());
        $completedInRounded = round($completedIn, 2);
        $playlist->update([
            'status' => Status::Completed,
            'channels' => 0, // not using...
            'synced' => now(),
            'errors' => null,
            'sync_time' => $completedIn,
            'progress' => $result['live_enabled'] ? 100 : 0,
            'vod_progress' => $result['vod_enabled'] ? 100 : 0,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
            ],
        ]);

        $message = "\"{$playlist->name}\" has been preprocessed successfully. You can now select the groups you would like to import and process the playlist again to import your selected groups. Preprocessing completed in {$completedInRounded} seconds.";
        Notification::make()
            ->success()
            ->title('Playlist Preprocessing Completed')
            ->body($message)
            ->broadcast($playlist->user);
        Notification::make()
            ->success()
            ->title('Playlist Preprocessing Completed')
            ->body($message)
            ->sendToDatabase($playlist->user);
    }
}
