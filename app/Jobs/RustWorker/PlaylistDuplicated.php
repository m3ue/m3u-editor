<?php

namespace App\Jobs\RustWorker;

use App\Jobs\DuplicatePlaylist;
use App\Models\Playlist;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust worker once it duplicated a playlist
 * (`playlist.duplicate`): sends DuplicatePlaylist's notifications. A failed copy was rolled
 * back, as the PHP job's transaction is.
 */
class PlaylistDuplicated
{
    /**
     * @param  array{result: array{playlist_id: int, name: string}, context: array{playlist_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['context']['playlist_id']);
        if ($playlist !== null) {
            DuplicatePlaylist::notifyDuplicated($playlist, $data['result']['name']);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{playlist_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['context']['playlist_id']);
        if ($playlist !== null) {
            DuplicatePlaylist::notifyFailed($playlist, $data['result']['message']);
        }

        $job->delete();
    }
}
