<?php

namespace App\Panel\Playlists;

use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\SyncPipelineService;

/**
 * Clear playlists' processing flags (cancelling the sync still in flight), so new syncs
 * can run. The status and progress stay as they are.
 */
class ResetPlaylistProcessing extends PanelAction
{
    public const PATH = 'playlists/reset-processing';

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
                'processing' => [
                    'live_processing' => false,
                    'vod_processing' => false,
                    'series_processing' => false,
                ],
            ]);
        }

        return ['reset' => $playlists->modelKeys()];
    }
}
