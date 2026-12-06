<?php

namespace App\Jobs\RustWorker;

use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Jobs\SyncPlexDvrJob;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app's token API when a write it served
 * needs work that stays in the editor's jobs: the Channel observer's Plex DVR sync after
 * a channel's enabled status changed, and a Custom Playlist's queued channel attach or
 * detach (as CustomPlaylistController queues them).
 */
class TokenApiJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is plex_dvr_sync, custom_playlist_attach or custom_playlist_detach
     */
    public function handle(Job $job, array $data): void
    {
        $input = $data['data'];

        match ($data['job']) {
            'plex_dvr_sync' => SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_observer'),
            'custom_playlist_attach' => AddItemsToCustomPlaylist::dispatch(
                userId: (int) $input['user_id'],
                itemIds: $input['item_ids'],
                customPlaylistId: (int) $input['custom_playlist_id'],
                data: $input['data'],
                type: 'channel',
            ),
            'custom_playlist_detach' => DetachItemsFromCustomPlaylist::dispatch(
                userId: (int) $input['user_id'],
                itemIds: $input['item_ids'],
                customPlaylistId: (int) $input['custom_playlist_id'],
                type: 'channel',
            ),
            default => null,
        };

        $job->delete();
    }
}
