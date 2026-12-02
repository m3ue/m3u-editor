<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Playlist;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-series` job once every
 * series category is imported: queues ProcessM3uImportComplete, as the last series chunk job
 * of the PHP import chain would have.
 */
class PlaylistSeriesImported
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

        PlaylistChannelsImported::complete($playlist, $data['batch_no'], $context, $guard);
        $job->delete();
    }
}
