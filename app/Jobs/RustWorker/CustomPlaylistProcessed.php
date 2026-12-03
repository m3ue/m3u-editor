<?php

namespace App\Jobs\RustWorker;

use App\Jobs\RunCustomPlaylistProcessing;
use App\Models\CustomPlaylist;
use App\Services\EpgCacheService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it ran a custom playlist's
 * processing rules (`custom-playlist.processing`): clears the playlist's EPG cache files, as
 * SortService does after each rule, and sends RunCustomPlaylistProcessing's notification.
 */
class CustomPlaylistProcessed
{
    /**
     * @param  array{result: array{sort_rules: int, renumber_rules: int, completed_in: float|int}, context: array{custom_playlist_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = CustomPlaylist::find($data['context']['custom_playlist_id']);
        $result = $data['result'];
        if ($playlist !== null && ($result['sort_rules'] + $result['renumber_rules']) > 0) {
            EpgCacheService::clearForCustomPlaylistId($playlist->id);
            (new RunCustomPlaylistProcessing($playlist))->notifyCompleted((int) $result['sort_rules'], (int) $result['renumber_rules'], (float) $result['completed_in']);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{custom_playlist_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("RunCustomPlaylistProcessing failed for custom playlist {$data['context']['custom_playlist_id']}: {$data['result']['message']}");
        $playlist = CustomPlaylist::find($data['context']['custom_playlist_id']);
        if ($playlist !== null) {
            (new RunCustomPlaylistProcessing($playlist))->notifyFailure();
        }

        $job->delete();
    }
}
