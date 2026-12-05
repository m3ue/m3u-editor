<?php

namespace App\Jobs\RustWorker;

use App\Models\ViewerWatchProgress;
use App\Services\WatchHistory\WatchHistoryScrobbler;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app once the Xtream API's update_progress saved a
 * Playlist Auth viewer's movie or episode progress: queues the delayed pushes to the auth's
 * watch history accounts (the ones the client doesn't scrobble to itself), as the editor's own
 * update_progress does.
 */
class WatchProgressRecorded
{
    /**
     * @param  array{progress_id: int, playlist_auth_id: int, client_scrobblers: mixed}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $progress = ViewerWatchProgress::find($data['progress_id']);

        if ($progress !== null) {
            app(WatchHistoryScrobbler::class)->queue(
                $progress,
                $data['playlist_auth_id'],
                WatchHistoryScrobbler::parseClientProviders($data['client_scrobblers'] ?? null),
            );
        }

        $job->delete();
    }
}
