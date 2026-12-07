<?php

namespace App\Panel\Playlists;

use App\Enums\Status;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\SyncPipelineService;

/**
 * Reset playlists' sync status so they can be processed again: the sync still in flight
 * is cancelled, then the status, progress and counts go back to pending.
 */
class ResetPlaylists extends PanelAction
{
    public const PATH = 'playlists/reset';

    public function __construct(private SyncPipelineService $syncPipeline) {}

    /**
     * @param  array<string, mixed>  $input
     * @return array{reset: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $playlists = $this->authorized($user, $input, Playlist::class);
        foreach ($playlists as $playlist) {
            // Stop the sync still in flight, so a new one doesn't run beside it
            $this->syncPipeline->cancelActiveRuns($playlist);
            $playlist->update([
                'status' => Status::Pending,
                'processing' => [
                    'live_processing' => false,
                    'vod_processing' => false,
                    'series_processing' => false,
                ],
                'progress' => 0,
                'series_progress' => 0,
                'vod_progress' => 0,
                'channels' => 0,
                'synced' => null,
                'errors' => null,
            ]);
        }

        return ['reset' => $playlists->modelKeys()];
    }
}
