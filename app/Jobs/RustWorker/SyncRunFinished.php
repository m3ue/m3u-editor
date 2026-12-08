<?php

namespace App\Jobs\RustWorker;

use App\Events\SyncCompleted;
use App\Models\Playlist;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it finished a sync run: fires
 * SyncCompleted for its playlist, as SyncPipelineService::finish() does.
 */
class SyncRunFinished
{
    /**
     * @param  array{sync_run_id: int, playlist_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        if ($playlist !== null) {
            event(new SyncCompleted($playlist, 'playlist', $data['sync_run_id']));
        }

        $job->delete();
    }
}
