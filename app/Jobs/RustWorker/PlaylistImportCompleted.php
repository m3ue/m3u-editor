<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Playlist;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `playlist.import-complete` job once it
 * has written the sync log and cleaned up removed content. Runs the rest of
 * ProcessM3uImportComplete: the provider EPG, the playlist's status and notifications, the
 * auto-sync rules of deleted categories, and the SyncPipeline hand-off. For an invalidated
 * sync it fails the run and the playlist and notifies the user instead.
 */
class PlaylistImportCompleted
{
    /**
     * @param  array{playlist_id: int, batch_no: string, result: array{outcome: string, completed_in: float, removed_category_ids?: list<int>, reason?: string, message?: string}, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $result = $data['result'];
        $playlist = Playlist::find($data['playlist_id']);
        $guard = new SkipIfSyncReset(Playlist::class, $data['playlist_id'], $context['queued_at'] ?? microtime(true));

        if ($playlist === null || $guard->wasReset()) {
            Log::info('Skipping Rust playlist import completion: the playlist was deleted or its sync was reset', ['playlist_id' => $data['playlist_id']]);
            $job->delete();

            return;
        }

        $user = User::findOrFail($playlist->user_id);
        $completion = PlaylistChannelsImported::completionJob($playlist, $data['batch_no'], $context);

        if ($result['outcome'] === 'canceled') {
            $completion->markCanceled($user, $playlist, $result['message'], $result['reason']);
            $job->delete();

            return;
        }

        $completion->createProviderEpg($user, $playlist);
        $completion->markCompleted($playlist, (float) $result['completed_in']);

        // Category::deleted's auto-sync pruning, for the categories the series cleanup deleted
        if (($result['removed_category_ids'] ?? []) !== []) {
            $playlist->fresh()?->pruneAutoSyncGroupIds($result['removed_category_ids'], 'series_categories');
        }

        $completion->handOffToPipeline($playlist, app(GeneralSettings::class));
        $job->delete();
    }
}
