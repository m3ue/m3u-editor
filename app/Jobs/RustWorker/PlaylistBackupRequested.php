<?php

namespace App\Jobs\RustWorker;

use App\Jobs\CreateBackup;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Throwable;

/**
 * Pushed onto the `import` queue by the Rust worker's playlist import once a playlist that
 * backs up before syncing has staged its rows: runs the backup, then hands the staged rows
 * back to the worker's `playlist.import-chunks` job. A failed backup fails the import
 * (`playlist.import-failed`).
 */
class PlaylistBackupRequested
{
    /**
     * @param  array{playlist_id: int, options: array<string, mixed>, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlistId = (int) $data['playlist_id'];
        $options = $data['options'];
        $context = $data['context'];

        if (Playlist::whereKey($playlistId)->exists()) {
            $guard = new SkipIfSyncReset(Playlist::class, $playlistId, $context['queued_at'] ?? microtime(true));
            Bus::chain($guard->guard([
                new CreateBackup(includeFiles: false),
                new StartRustPlaylistChunks($options, $context),
            ]))
                ->onConnection('redis')
                ->onQueue('import')
                ->catch(function (Throwable $e) use ($playlistId, $options, $context) {
                    app(RustWorker::class)->push('playlist.import-failed', [
                        'playlist_id' => $playlistId,
                        'batch_no' => (string) $options['batch_no'],
                        'failure' => ['kind' => 'chain', 'message' => $e->getMessage()],
                        'context' => $context,
                    ]);
                })->dispatch();
        }

        $job->delete();
    }
}
